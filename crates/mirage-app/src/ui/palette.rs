//! The command palette: a float over the window that finds a command by its words and runs it.

use rune::{Color, El, Icon, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::headless::Dialog;
use rune_kit::{Kit, TextInput};

use crate::backend::gateway::Phase;
use crate::commands::Command;
use crate::model::run_blocker;
use crate::screens::settings::Tab;
use crate::screens::{chat, connections, environments, jobs, runs};
use crate::settings::Appearance;
use crate::state::{Screen, State};
use crate::theme::{self, size, space};
use crate::ui::choice::Choice;
use crate::ui::{self, icons};

pub struct Palette {
    pub query: TextEdit,
    /// The row Return runs, as its place among the rows shown.
    pub at: usize,
}

/// One command the palette offers, under its group's name.
pub struct Row {
    pub group: &'static str,
    pub glyph: &'static Icon,
    pub label: String,
    pub detail: String,
    pub command: Command,
}

/// The groups shown before anything is typed.
const AT_REST: [&str; 4] = ["Here", "Go to", "Do", "Chats"];
const MOST: usize = 40;
const WIDTH: f32 = 600.0;
const TOP: f32 = 88.0;
const INPUT: f32 = 48.0;
const LIST: f32 = 352.0;
const ROW: f32 = 32.0;

/// The lists it offers are read again as it opens, so a chat or a run made elsewhere is there.
pub fn open(s: &mut State) {
    if s.backend().is_some() {
        chat::load_list(s);
        s.load_environments();
        runs::load(s);
        jobs::load_jobs(s);
        connections::refresh(s);
    }
    s.menu = None;
    s.palette = Some(Palette { query: TextEdit::new(""), at: 0 });
    retarget(s);
}

/// Open on `query`, as if it had been typed.
pub fn open_on(s: &mut State, query: &str) {
    open(s);
    if let Some(p) = s.palette.as_mut() {
        p.query = TextEdit::new(query);
    }
    retarget(s);
}

pub fn close(s: &mut State) {
    s.palette = None;
}

pub fn toggle(s: &mut State) {
    if s.palette.is_some() { close(s) } else { open(s) }
}

/// Every command it can offer in the window as it is.
fn offered(s: &State) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |group: &'static str, glyph: &'static Icon, label: String, detail: String, command: Command| rows.push(Row { group, glyph, label, detail, command });
    let named = |command: Command| (command.name(s), command);
    let mut here = Vec::new();
    match s.screen {
        Screen::Environments if environments::editing(s).is_some() => {
            if environments::offers_run(s) {
                here.push((&icons::PLAY, Command::RunEnvironment));
            }
            here.push((&icons::RECORD, Command::Record));
        }
        Screen::Runs if runs::page_open(s) => {
            if runs::offers_again(s) {
                here.push((&icons::REDO, Command::RunAgain));
            }
            if runs::command(s).is_some() {
                here.push((&icons::COPY, Command::CopyCommand));
            }
        }
        Screen::Chat if s.chat.chat.is_some() => here.push((&icons::CHECK, Command::Judge)),
        _ => {}
    }
    for (glyph, command) in here {
        let (label, command) = named(command);
        add("Here", glyph, label, String::new(), command);
    }
    for screen in Screen::ALL {
        add("Go to", crate::shell::glyph(screen), screen.title().to_owned(), String::new(), Command::Go(screen));
    }
    let mut does = vec![(&icons::PLAY, Command::NewRun), (&icons::PLUS, Command::NewChat), (&icons::PLUS, Command::NewConnection), (&icons::PLUS, Command::NewEnvironment)];
    match s.gw.phase {
        Phase::Running => does.push((&icons::PAUSE, Command::Gateway)),
        Phase::Paused | Phase::Failed(_) => does.push((&icons::PLAY, Command::Gateway)),
        Phase::Starting => {}
    }
    does.extend(Appearance::ALL.iter().filter(|a| **a != s.settings.appearance).map(|a| (&icons::THEME, Command::Theme(*a))));
    does.push((&icons::SIDEBAR, Command::Sidebar));
    for (glyph, command) in does {
        let (label, command) = named(command);
        add("Do", glyph, label, String::new(), command);
    }
    for (id, title, about) in chat::named(s) {
        add("Chats", &icons::CHAT, title, about, Command::OpenChat(id));
    }
    for (name, title) in connections::listed(s) {
        add("Connections", &icons::CONNECTIONS, title, String::new(), Command::OpenConnection(name));
    }
    for r in &s.environments {
        add("Environments", &icons::ENVIRONMENTS, r.name.clone(), String::new(), Command::OpenEnvironment(r.name.clone()));
    }
    for r in s.environments.iter().filter(|r| run_blocker(r).is_none()) {
        add("Start a run", &icons::PLAY, format!("Run {}…", r.name), String::new(), Command::RunOn(r.name.clone()));
    }
    for (id, title, when) in runs::named(s) {
        add("Runs", &icons::RUNS, title, when, Command::OpenRun(id));
    }
    for tab in Tab::ALL {
        add("Settings", &icons::SETTINGS, Command::Settings(*tab).name(s), String::new(), Command::Settings(*tab));
    }
    rows
}

/// The rows the query leaves: every command holding all its words, those whose name starts with
/// the first one first, kept in their groups. With nothing typed, the groups a jump starts from.
pub fn rows(s: &State) -> Vec<Row> {
    let Some(p) = &s.palette else { return Vec::new() };
    let query = p.query.text.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found = offered(s);
    let Some(first) = words.first() else {
        found.retain(|r| AT_REST.contains(&r.group));
        found.truncate(MOST);
        return found;
    };
    found.retain(|r| {
        let hay = format!("{} {} {}", r.group, r.label, r.detail).to_lowercase();
        words.iter().all(|w| hay.contains(w))
    });
    found.sort_by_key(|r| !r.label.to_lowercase().starts_with(first));
    found.truncate(MOST);
    let mut groups: Vec<&str> = Vec::new();
    for r in &found {
        if !groups.contains(&r.group) {
            groups.push(r.group);
        }
    }
    found.sort_by_key(|r| groups.iter().position(|g| *g == r.group));
    found
}

fn row_key(i: usize) -> String {
    format!("palette-row-{i}")
}

/// Puts the choice on the first row that can run: after the query changed, or as it opens.
fn retarget(s: &mut State) {
    let first = rows(s).iter().position(|r| r.command.blocked(s).is_none()).unwrap_or(0);
    if let Some(p) = s.palette.as_mut() {
        p.at = first;
    }
}

fn run(s: &mut State, tx: &mut Tx, i: usize) {
    let Some(command) = rows(s).into_iter().nth(i).map(|r| r.command) else { return };
    if command.blocked(s).is_some() {
        return;
    }
    close(s);
    command.run(s, tx);
}

/// A key while it is open, before its field hears it: the arrows move the choice over the rows
/// that can run, Return runs it, and Escape or the palette's own keys close it. Typing goes on to
/// the field.
pub fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(at) = s.palette.as_ref().map(|p| p.at) else { return false };
    // As `view` shows it: the rows may have changed under the choice since a key last moved it.
    let at = at.min(rows(s).len().saturating_sub(1));
    match ev.key {
        Key::Escape => close(s),
        Key::Enter => run(s, tx, at),
        Key::Up | Key::Down => {
            let open: Vec<bool> = rows(s).iter().map(|r| r.command.blocked(s).is_none()).collect();
            let next = if ev.key == Key::Down { (at + 1..open.len()).find(|i| open[*i]) } else { (0..at.min(open.len())).rev().find(|i| open[*i]) };
            if let (Some(next), Some(p)) = (next, s.palette.as_mut()) {
                p.at = next;
                tx.scroll_into_view(row_key(next));
            }
        }
        _ if Command::Palette.strokes().first().is_some_and(|chord| chord.matches_tx(ev, tx)) => close(s),
        _ => return false,
    }
    true
}

fn row_el(s: &State, k: &Kit, i: usize, r: &Row, chosen: bool) -> El {
    let blocked = r.command.blocked(s);
    let ink = if blocked.is_some() { k.c.text_faint } else { k.c.text_base };
    let detail = blocked.clone().unwrap_or_else(|| r.detail.clone());
    let mut e = row()
        .key(row_key(i))
        .role("option")
        .label(format!("{}: {}", r.group, r.label))
        .description(detail.clone())
        .checked(chosen)
        .disabled(blocked.is_some())
        .w_full()
        .h(ROW)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(k.radius.md)
        .fill(if chosen { k.c.layer_02 } else { Color::TRANSPARENT })
        .child(icon(r.glyph, size::ICON).color(if blocked.is_some() { k.c.icon_faint } else { k.c.text_muted }).a11y_hidden())
        .child(text(r.label.clone()).font(k.ty.ui).color(ink).truncate().shrink().a11y_hidden())
        .child(text(detail).font(k.ty.ui).color(k.c.text_faint).truncate().grow(1.0).shrink().w(0.0).a11y_hidden())
        .children(ui::keycap(k, &r.command.shown_caps(s)));
    if blocked.is_none() {
        e = e.cursor(rune::Cursor::Pointer).on_press(move |s: &mut State, tx: &mut Tx| run(s, tx, i));
        if !chosen {
            e = k.interactive_with(e, k.c.layer_01, k.c.layer_02);
        }
    }
    e
}

fn hint(k: &Kit, keys: &[&str], does: &str) -> El {
    let caps: Vec<String> = keys.iter().map(|key| (*key).to_owned()).collect();
    row().gap(6.0).items_center().children(ui::keycap(k, &caps)).child(text(does.to_owned()).font(k.ty.text_xsmall).color(k.c.text_faint))
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(p) = &s.palette else { return };
    let rows = rows(s);
    let at = p.at.min(rows.len().saturating_sub(1));
    let input = TextInput::new(&p.query)
        .plain()
        .label("Search or jump")
        .placeholder("Go to a screen, open a run, start something")
        .text_style(TextStyle { size: 15.0, line_height: 20.0, ..k.ty.ui })
        .height(INPUT)
        .width(None)
        .autofocus()
        .active_descendant((!rows.is_empty()).then(|| row_key(at)))
        .on_edit_opt(|s: &mut State| s.palette.as_mut().map(|p| &mut p.query))
        .on_change(|s: &mut State, _: &mut Tx| retarget(s))
        .build(k)
        .key("palette-input");
    let mut list = col()
        .key("palette-list")
        .role("listbox")
        .label("Commands")
        .w_full()
        .max_h(LIST)
        .px(space::S)
        .pt(space::XS)
        .pb(space::S)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .scroll(ScrollSpec::default());
    let mut group = "";
    for (i, r) in rows.iter().enumerate() {
        if r.group != group {
            group = r.group;
            list = list.child(row().w_full().px(space::S).pt(6.0).pb(space::HAIR).child(text(group).font(k.ty.text_xsmall).color(k.c.text_faint)).a11y_hidden());
        }
        list = list.child(row_el(s, k, i, r, i == at));
    }
    if rows.is_empty() {
        let none = format!("Nothing matches “{}”", p.query.text.trim());
        list = col()
            .key("palette-none")
            .role("status")
            .label(none.clone())
            .w_full()
            .px(18.0)
            .py(space::L)
            .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
            .child(text(none).font(k.ty.ui).color(k.c.text_faint).a11y_hidden());
    }
    let foot = row()
        .key("palette-keys")
        .w_full()
        .px(18.0)
        .py(space::S)
        .gap(space::L)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(hint(k, &["↑", "↓"], "move"))
        .child(hint(k, &["↵"], "open"))
        .child(hint(k, &["Esc"], "close"))
        .a11y_hidden();
    let panel = col()
        .w_full()
        .max_w(WIDTH)
        .shrink()
        .min_h(0.0)
        .radius(theme::radius::DIALOG)
        .fill(theme::float(k))
        .child(row().w_full().px(space::S).child(input))
        .child(list)
        .child(foot)
        .token_motion(k.motion.overlay);
    Dialog::new("palette")
        .open(true)
        .label("Command palette")
        .scrim(el().fill(k.c.scrim).token_motion(k.motion.overlay))
        .layer_box(col().items_center().pt(TOP).px(space::L).pb(space::L))
        .content(k.elevate(panel, &k.elevation.overlay))
        .on_close(|s: &mut State| close(s))
        .build(layer);
}
