//! A connection's setup: how each kind of client connects to it, copying that, and whether a
//! client has used it yet.

use rune::{El, ScrollSpec, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::backend::ClientSetup;
use crate::model::ConversationRow;
use crate::state::{EVERY_CLIENT, State};
use crate::ui;
use crate::ui::choice::{self, Choice};

/// The clients the setup panel has a recipe for, each with only what that client needs, in the
/// order its control shows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClientKind {
    #[default]
    ClaudeCode,
    Codex,
    Terminal,
    ApiSdk,
    AnyClient,
}

impl Choice for ClientKind {
    const ALL: &'static [ClientKind] = &[ClientKind::ClaudeCode, ClientKind::Codex, ClientKind::Terminal, ClientKind::ApiSdk, ClientKind::AnyClient];

    fn label(self) -> &'static str {
        match self {
            ClientKind::ClaudeCode => "Claude Code",
            ClientKind::Codex => "Codex",
            ClientKind::Terminal => "Terminal",
            ClientKind::ApiSdk => "API / SDK",
            ClientKind::AnyClient => "Any client",
        }
    }
}

/// What the setup panel shows one kind of client: the one thing most of them need, and what a
/// client started another way takes instead. Every command, URL and variable in it is the
/// engine's ([`ClientSetup`]); only the words around them are written here.
#[derive(Debug, PartialEq)]
pub struct Recipe {
    pub lead: &'static str,
    pub text: String,
    pub note: &'static str,
    /// At most [`MORE_KEYS`]' worth: each has its own Copy button.
    pub more: Vec<More>,
}

/// One more thing to copy under a [`Recipe`]'s first.
#[derive(Debug, PartialEq)]
pub struct More {
    pub say: String,
    /// Its Copy button's label.
    pub copy: &'static str,
    pub text: String,
}

/// The keys of a recipe's further blocks and their Copy buttons, in order.
const MORE_KEYS: [(&str, &str); 2] = [("setup-vars", "setup-copy-vars"), ("setup-more", "setup-copy-more")];

impl ClientKind {
    /// This client's recipe on the connection `setup` is for.
    pub fn recipe(self, setup: &ClientSetup) -> Recipe {
        match self {
            ClientKind::ClaudeCode => Recipe {
                lead: "Run this in a terminal",
                text: setup.claude.clone(),
                note: "Each Claude Code conversation shows up under Conversations, and can be given its own environment.",
                more: vec![More {
                    say: format!(
                        "Starting Claude Code from another app (the Agent SDK, an editor)? Give it these variables instead, and pass --settings '{{\"skipWebFetchPreflight\": true}}', or, if it can't, set CLAUDE_CONFIG_DIR={} (a Claude home with that setting; give it your credentials as variables).",
                        setup.claude_home
                    ),
                    copy: "Copy variables",
                    text: setup.claude_vars.clone(),
                }],
            },
            ClientKind::Codex => Recipe {
                lead: "Run this in a terminal",
                text: setup.codex.command.clone(),
                note: "Each Codex conversation shows up under Conversations, and can be given its own environment. Codex keeps its own sign-in. With an environment attached, a request that declares OpenAI's hosted web search is refused: OpenAI runs that search where mirage can't answer it.",
                more: vec![
                    More {
                        say: "Starting Codex another way (an editor, a script)? Codex takes its base URL only from its configuration: add this to its arguments, and give it the variables under Any client so pages its shell fetches come through mirage's proxy.".into(),
                        copy: "Copy argument",
                        text: setup.codex.args.clone(),
                    },
                    More { say: "Or, where you can't pass arguments, put this line in Codex's config.toml.".into(), copy: "Copy line", text: setup.codex.config.clone() },
                ],
            },
            ClientKind::Terminal => Recipe {
                lead: "Run this in a terminal, then start any client there",
                text: setup.shell.clone(),
                note: "Keep that terminal for the client: other tools in it would fetch through mirage's proxy too.",
                more: Vec::new(),
            },
            ClientKind::ApiSdk => Recipe {
                lead: "An Anthropic API client: use this as its base URL",
                text: setup.base_url.clone(),
                note: "ANTHROPIC_BASE_URL, or base_url in an Anthropic SDK; nothing else. The gateway answers the server web_search and web_fetch tools itself. A client that fetches pages itself also needs the proxy: see Any client.",
                more: vec![More {
                    say: "An OpenAI API client: use this one, as OPENAI_BASE_URL or base_url in an OpenAI SDK. With an environment attached, a request that declares OpenAI's hosted web search is refused: OpenAI runs that search where mirage can't answer it.".into(),
                    copy: "Copy OpenAI URL",
                    text: setup.codex.base_url.clone(),
                }],
            },
            ClientKind::AnyClient => Recipe {
                lead: "Set these in the client's environment",
                text: setup.lines.clone(),
                note: "One per line, for an app's settings or a .env file, plus the credentials the client already uses. An Anthropic API client reads ANTHROPIC_BASE_URL and an OpenAI one OPENAI_BASE_URL; the rest send the pages either fetches through mirage's proxy. Claude Code also needs skipWebFetchPreflight: true (pass it with --settings, or set CLAUDE_CONFIG_DIR to the Claude home named under Claude Code), and Codex the argument under Codex.",
                more: Vec::new(),
            },
        }
    }
}

/// How long a Copy button reads "Copied", in ticks (seconds).
const COPIED_TICKS: u64 = 2;

/// The setup names the gateway's port (and its proxy's): when the gateway moved or stopped, the
/// one shown is out of date, so it goes and is asked for again.
pub(super) fn follow_gateway(s: &mut State) {
    let now = (s.gw.port, s.gw.proxy_port, s.gw.running());
    let c = &mut s.connections;
    if c.setup_gateway == Some(now) {
        return;
    }
    let first = c.setup_gateway.is_none();
    c.setup_gateway = Some(now);
    if !first && c.selected.is_some() {
        load_setup(s);
    }
}

/// Asks for the selected connection's setup, dropping the one shown: Copy waits for it, so it
/// never copies another connection's lines or an old port.
pub(super) fn load_setup(s: &mut State) {
    s.connections.setup_for.bump();
    s.connections.setup = None;
    let Some(name) = s.connections.selected.clone().filter(|n| n != EVERY_CLIENT) else {
        return;
    };
    s.net_for(|s| s.connections.setup_for, move |b| b.client_setup(&name), |s, _, r| s.connections.setup = Some(r));
}

/// Copies `text` and marks `what` (a Copy button's key, or `row:<connection>`) as just copied.
pub(super) fn copy(s: &mut State, text: String, what: String) {
    // Scenes and tests have no engine, and leave the clipboard alone.
    if s.bridge.is_some() {
        crate::tray::copy(&text);
    }
    s.connections.copied = Some((what, s.tick));
}

/// `what` was copied a moment ago: its button reads "Copied".
pub(super) fn just_copied(s: &State, what: &str) -> bool {
    s.connections.copied.as_ref().is_some_and(|(w, t)| w == what && s.tick <= t + COPIED_TICKS)
}

/// The part of a connection's setup a menu's Copy item copies.
pub(super) type Pick = fn(ClientSetup) -> String;

/// Copies the part `pick` takes of connection `name`'s setup without selecting it: the
/// right-click and ⋯ menus' Copy items. The connection's row says "Copied".
pub(super) fn copy_setup(s: &mut State, name: String, pick: Pick) {
    let asked = name.clone();
    s.net(
        move |b| b.client_setup(&name),
        move |s, tx, r| match r {
            Ok(x) => {
                let what = format!("row:{}", x.connection);
                copy(s, pick(x), what);
            }
            // Not on the detail: it may show another connection.
            Err(e) => s.show_notice(tx, format!("Couldn't copy {asked}'s setup: {e}")),
        },
    );
}

/// How a client connects, and whether one has. `folds` says the connection has conversations to
/// list (seen, or known by an environment of their own), which come first: the setup folds behind
/// a button.
pub(super) fn setup_panel(s: &State, k: &Kit, conversations: &[ConversationRow], folds: bool) -> El {
    let c = &s.connections;
    let selected = c.selected.clone().unwrap_or_default();
    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, "Connect a client")).child(ui::spacer());
    if folds {
        // One key for Show and Hide, so focus stays on the button that changed its word.
        let label = if c.setup_folded { "Show setup" } else { "Hide setup" };
        head = head.child(
            Button::new(label).variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.connections.setup_folded = !s.connections.setup_folded).build(k).expanded(!c.setup_folded).key("setup-toggle"),
        );
    }
    let mut p = ui::panel(k).key("setup-panel").child(head);
    if c.setup_folded && folds {
        return p.child(connection_status(k, &selected, conversations));
    }
    p = p.child(choice::segmented(c.client_kind).label("Client").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.client_kind = ClientKind::at(i)).build(k).key("client-kind"));
    let setup = match &c.setup {
        Some(Ok(x)) if x.connection == selected => x.clone(),
        Some(Err(e)) => return p.child(ui::error(k, e)),
        _ => return p.child(ui::faint(k, "Loading…").key("setup-loading")),
    };
    let Recipe { lead, text: body, note, more } = c.client_kind.recipe(&setup);
    let code = |key: &'static str, text: String| {
        col()
            .key(key)
            .w_full()
            .padding(10.0)
            .radius(k.radius.sm)
            .fill(k.c.layer_01)
            .max_h(220.0)
            .scroll(ScrollSpec::default())
            .child(rune::text(text).font(k.ty.mono).color(k.c.text_base).wrap().selectable(true))
    };
    // Each Copy button says "Copied" itself, keyed by what it copies (the client too, so
    // switching clients doesn't carry the word over).
    let copy_button = |label: &str, key: &'static str, text: String| {
        let what = format!("{key}:{}:{}", c.client_kind.index(), setup.connection);
        let label = if just_copied(s, &what) { "Copied".to_owned() } else { label.to_owned() };
        Button::new(label).variant(ButtonVariant::Neutral).on_press(move |s: &mut State| copy(s, text.clone(), what.clone())).build(k).key(key)
    };
    let mut first = col()
        .w_full()
        .gap(6.0)
        .child(row().w_full().gap(8.0).items_center().child(ui::body(k, lead).shrink().grow(1.0)).child(copy_button("Copy", "setup-copy", body.clone())))
        .child(code("setup-text", body))
        .child(ui::faint(k, note).wrap());
    for (More { say, copy, text }, (key, copy_key)) in more.into_iter().zip(MORE_KEYS) {
        first = first.child(row().w_full().gap(8.0).items_center().child(ui::faint(k, say).wrap().shrink().grow(1.0)).child(copy_button(copy, copy_key, text.clone())));
        first = first.child(code(key, text));
    }
    p = p.child(step(k, "1", first)).child(step(k, "2", ui::body(k, "Send it any message. Its conversations show up under Conversations.")));
    p.child(connection_status(k, &setup.connection, conversations))
}

/// A numbered step in the setup panel.
fn step(k: &Kit, n: &str, content: El) -> El {
    let badge = col().w(20.0).h(20.0).radius(10.0).border(1.0, k.c.border_weak).items_center().justify_center().child(ui::faint(k, n));
    row().w_full().gap(10.0).items_start().child(badge).child(col().grow(1.0).shrink().w(0.0).child(content))
}

/// Whether a client has used the connection yet: setting one up shouldn't end in a guess.
fn connection_status(k: &Kit, name: &str, conversations: &[ConversationRow]) -> El {
    let latest = conversations.iter().max_by(|a, b| a.conversation.last_seen.total_cmp(&b.conversation.last_seen));
    let (color, say) = match latest {
        None => (k.c.warning.icon, format!("Waiting for the first request on {name}…")),
        Some(x) => {
            let n = conversations.len();
            let count = if n == 1 { "1 conversation".to_owned() } else { format!("{n} conversations") };
            let client = if x.conversation.client.is_empty() { String::new() } else { format!(" · latest from {}", x.conversation.client) };
            (k.c.success.icon, format!("Connected: {count}{client}"))
        }
    };
    row().key("connection-status").w_full().gap(8.0).items_center().child(ui::dot(color)).child(ui::muted(k, say).shrink().truncate())
}
