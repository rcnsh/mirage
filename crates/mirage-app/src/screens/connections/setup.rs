//! A connection's setup: how each kind of client connects to it, copying that, and whether a
//! client has used it yet.

use rune::{El, Tx, col, row};
use rune_kit::Kit;

use crate::backend::ClientSetup;
use crate::model::ConversationRow;
use crate::state::{EVERY_CLIENT, State};
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};

use super::conversation::client_of;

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

/// Every command, URL and variable in it is the engine's ([`ClientSetup`]); only the words around
/// them are written here.
#[derive(Debug, PartialEq)]
pub struct Recipe {
    pub lead: &'static str,
    pub text: String,
    pub note: &'static str,
    pub more: Vec<More>,
}

#[derive(Debug, PartialEq)]
pub struct More {
    pub say: String,
    pub copy: &'static str,
    pub text: String,
}

const MORE_KEYS: [(&str, &str); 2] = [("setup-vars", "setup-copy-vars"), ("setup-more", "setup-copy-more")];

impl ClientKind {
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

const COPIED_TICKS: u64 = 2;

/// The setup names the gateway's ports, so one shown for a gateway that moved or stopped goes.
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

/// Copy waits for it, so it never copies another connection's lines or an old port.
pub(super) fn load_setup(s: &mut State) {
    s.connections.setup_for.bump();
    s.connections.setup = None;
    let Some(name) = s.connections.selected.clone().filter(|n| n != EVERY_CLIENT) else {
        return;
    };
    s.net_for(|s| s.connections.setup_for, move |b| b.client_setup(&name), |s, _, r| s.connections.setup = Some(r));
}

pub(super) fn copy(s: &mut State, text: String, what: String) {
    // Scenes and tests have no engine, and leave the clipboard alone.
    if s.bridge.is_some() {
        crate::tray::copy(&text);
    }
    s.connections.copied = Some((what, s.tick));
}

pub(super) fn just_copied(s: &State, what: &str) -> bool {
    s.connections.copied.as_ref().is_some_and(|(w, t)| w == what && s.tick <= t + COPIED_TICKS)
}

pub(super) type Pick = fn(ClientSetup) -> String;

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

/// A connection's Connect a client section. Once a client has used the connection (`folds`) it can
/// fold to its status alone.
pub(super) fn setup(s: &State, k: &Kit, conversations: &[ConversationRow], folds: bool) -> El {
    let c = &s.connections;
    let selected = c.selected.clone().unwrap_or_default();
    let folded = c.setup_folded && folds;
    // Folded, its status takes the tabs' place.
    let mut head = if folded {
        ui::line().child(connection_status(k, &selected, conversations).grow(1.0).shrink().w(0.0))
    } else {
        let clients =
            choice::segmented(c.client_kind).label("Client").as_tabs().fit().on_pick(|s: &mut State, i, _: &mut Tx| s.connections.client_kind = ClientKind::at(i)).build(k).key("client-kind");
        ui::line().child(row().shrink().min_w(0.0).ml(-ui::EDGE).child(clients)).child(ui::spacer())
    };
    if folds {
        // One key for Show and Hide, so focus stays on the button that changed its word.
        let label = if c.setup_folded { "Show setup" } else { "Hide setup" };
        head = head
            .child(ui::button::quiet(label).on_press(|s: &mut State| s.connections.setup_folded = !s.connections.setup_folded).build(k).expanded(!c.setup_folded).mr(-ui::EDGE).key("setup-toggle"));
    }
    let section = col().w_full().child(head);
    if folded {
        return section;
    }
    let setup = match &c.setup {
        Some(Ok(x)) if x.connection == selected => x.clone(),
        Some(Err(e)) => return section.child(ui::error(k, e).pt(space::M)),
        _ => return section.child(ui::line().key("setup-loading").mt(space::S).child(ui::spinner(k)).child(ui::muted(k, "Loading…"))),
    };
    let Recipe { lead, text: body, note, more } = c.client_kind.recipe(&setup);
    // Each Copy button says "Copied" itself, keyed by what it copies (the client too, so
    // switching clients doesn't carry the word over).
    let copyable = |key: &'static str, text: String, label: &str, copy_key: &'static str| {
        let what = format!("{copy_key}:{}:{}", c.client_kind.index(), setup.connection);
        let label = if just_copied(s, &what) { "Copied".to_owned() } else { label.to_owned() };
        let code = rune::text(text.clone()).font(k.ty.mono).color(k.c.text_base).wrap_anywhere().selectable(true);
        row()
            .w_full()
            .gap(space::M)
            .items_start()
            .pt(6.0)
            .pb(10.0)
            .child(col().key(key).grow(1.0).shrink().w(0.0).py(space::XS).child(ui::quote(k, code)))
            .child(ui::copy_button(k, label, move |s: &mut State| copy(s, text.clone(), what.clone())).key(copy_key))
    };
    let words = |el: El| row().w_full().max_w(WORDS).child(el.grow(1.0).shrink().w(0.0));
    let mut recipe = col().w_full().pt(space::M).child(step(k, "1", lead)).child(copyable("setup-text", body, "Copy", "setup-copy")).child(words(ui::fact(k, note).wrap()));
    for (More { say, copy, text }, (key, copy_key)) in more.into_iter().zip(MORE_KEYS) {
        recipe = recipe.child(words(ui::body(k, say)).pt(14.0)).child(copyable(key, text, copy, copy_key));
    }
    recipe =
        recipe.child(step(k, "2", "Send it any message. Its conversations show up under Conversations.").pt(14.0)).child(connection_status(k, &setup.connection, conversations).w_full().pt(space::S));
    section.child(recipe)
}

/// A paragraph of the recipe is no wider.
const WORDS: f32 = 640.0;

/// What a step of the recipe asks for, after its number.
fn step(k: &Kit, n: &str, say: &str) -> El {
    row().w_full().gap(space::S).items_start().child(ui::fact(k, n)).child(rune::text(say.to_owned()).font(k.ty.ui_medium).color(k.c.text_base).wrap().grow(1.0).shrink().w(0.0))
}

/// Whether a client has used the connection yet, as one status mark.
fn connection_status(k: &Kit, name: &str, conversations: &[ConversationRow]) -> El {
    let latest = conversations.iter().max_by(|a, b| a.conversation.last_seen.total_cmp(&b.conversation.last_seen));
    let mark = match latest {
        None => ui::status_waiting(k, format!("Waiting for the first request on {name}…")),
        Some(x) => {
            let n = conversations.len();
            let count = if n == 1 { "1 conversation".to_owned() } else { format!("{n} conversations") };
            ui::status_mark(k, k.c.success.icon, format!("Connected: {count}, latest from {}", client_of(&x.conversation)))
        }
    };
    row().key("connection-status").child(mark)
}
