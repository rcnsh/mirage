//! Every right-click menu in the app. An element records what was clicked into [`State::menu`];
//! [`view`] draws the one open menu with the items the owning screen gives. One slot for the app,
//! because one menu is open at a time and a transcript's calls show on three screens.

use rune::{El, PointerPress, Tx};
use rune_kit::{Kit, Menu, MenuItem, context_menu};

use crate::screens::{chat, connections, environments, runs};
use crate::state::State;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Chat(String),
    /// A gateway connection, by name ([`crate::state::EVERY_CLIENT`] for the default).
    Connection(String),
    Environment(String),
    /// A run on Runs, by its id in the list ([`crate::screens::runs::Run::id`]).
    Run(String),
    Conversation(String),
    /// A conversation of the connection shown that the gateway has no row for, by the id of the
    /// rule that names it.
    Unseen(String),
    Page {
        environment: String,
        url: String,
    },
    Call {
        function: String,
        target: String,
        result: Option<String>,
    },
    Message(String),
}

pub fn opens(target: Target) -> impl Fn(&mut State, PointerPress, &mut Tx) + 'static {
    move |s: &mut State, p: PointerPress, _: &mut Tx| s.menu = Some((target.clone(), p))
}

/// `menu-` and `key`, which no row's key starts with.
pub fn key(key: &str) -> String {
    format!("menu-{key}")
}

pub fn act(label: &str, key: &str, f: impl Fn(&mut State) + 'static) -> MenuItem {
    MenuItem::new(label).key(self::key(key)).on_select(move |s: &mut State| {
        s.menu = None;
        f(s)
    })
}

pub fn copy(label: &str, key: &str, value: impl Into<String>) -> MenuItem {
    let value = value.into();
    MenuItem::new(label).key(self::key(key)).on_select_tx(move |s: &mut State, tx: &mut Tx| {
        s.menu = None;
        tx.copy(value.clone())
    })
}

pub fn browse(label: &str, key: &str, url: impl Into<String>) -> MenuItem {
    let url = url.into();
    MenuItem::new(label).key(self::key(key)).on_select_tx(move |s: &mut State, tx: &mut Tx| {
        s.menu = None;
        if let Err(e) = tx.open_url(&url) {
            s.show_notice(tx, format!("Couldn't open {url}: {e:?}"));
        }
    })
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if let Some(menu) = open_menu(s) {
        menu.build_overlay(k, layer);
    }
}

/// So it can't reappear unasked when the target comes back.
pub fn forget_gone(s: &mut State) -> bool {
    let gone = s.menu.is_some() && open_menu(s).is_none();
    if gone {
        s.menu = None;
    }
    gone
}

fn open_menu(s: &State) -> Option<Menu> {
    let (target, at) = s.menu.as_ref()?;
    let menu = context_menu("context-menu", rune::col(), Some(*at)).on_close(|s: &mut State| s.menu = None);
    match target {
        Target::Chat(id) => chat::chat_menu(s, id, menu),
        Target::Connection(name) => connections::connection_menu(s, name, menu),
        Target::Environment(name) => environments::menu(s, name, menu),
        Target::Run(id) => runs::menu(s, id, menu),
        Target::Conversation(id) => connections::conversation_menu(s, id, menu),
        Target::Unseen(rule) => connections::unseen_menu(s, rule, menu),
        Target::Page { environment, url } => environments::page_menu(s, environment, url, menu),
        Target::Call { function, target, result } => Some(call_menu(function, target, result.as_deref(), menu)),
        Target::Message(id) => chat::message_menu(s, id, menu),
    }
}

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
