//! The window around a screen: the sidebar (the lockup, the navigation with the current screen's
//! items under its row, what is running, the gateway), the title band's trail, and the lines above
//! the screen.

use rune::{Current, El, Icon, IntoPressHandler, ScrollSpec, TextStyle, Tx, TxHandler, col, icon, row, text};
use rune_kit::{Kit, Placement, Tooltip};

use crate::app::gateway_says;
use crate::backend::gateway::Phase;
use crate::commands::Command;
use crate::screens::{self, chat, connections, environments, jobs, runs};
use crate::state::{Screen, State};
use crate::theme::{self, size, space};
use crate::ui::button::Look;
use crate::ui::{self, Crumbs, button, icons};
use mirage_gateway::GatewayProblem;

const SECTIONS: [(&str, [Screen; 2]); 3] = [("Explore", [Screen::Chat, Screen::Connections]), ("Measure", [Screen::Environments, Screen::Runs]), ("Mirage", [Screen::Settings, Screen::About])];

pub(crate) fn glyph(screen: Screen) -> &'static Icon {
    match screen {
        Screen::Chat => &icons::CHAT,
        Screen::Connections => &icons::CONNECTIONS,
        Screen::Environments => &icons::ENVIRONMENTS,
        Screen::Runs => &icons::RUNS,
        Screen::Settings => &icons::SETTINGS,
        Screen::About => &icons::ABOUT,
    }
}

pub(crate) fn has_open(s: &State, screen: Screen) -> bool {
    match screen {
        Screen::Chat => s.chat.selected.is_some(),
        Screen::Connections => s.connections.selected.is_some(),
        Screen::Environments => s.library.selected.is_some(),
        Screen::Runs => runs::page_open(s),
        Screen::Settings | Screen::About => false,
    }
}

/// A press on a screen's row: go there, to what was open there. On the screen already, it closes
/// the open item, which shows the screen's list.
pub fn go(s: &mut State, screen: Screen) {
    if s.screen != screen {
        return s.enter(screen);
    }
    match screen {
        Screen::Chat => chat::close(s),
        Screen::Connections => connections::close(s),
        Screen::Environments => environments::close(s),
        Screen::Runs => runs::close(s),
        Screen::Settings | Screen::About => {}
    }
}

fn ring(k: &Kit, e: El) -> El {
    // Inside the row, so the sidebar's scroll clip never cuts it.
    e.focus_ring(2.0, -2.0, k.c.border_focus).focus_ring_radius(k.radius.md)
}

fn head(k: &Kit, name: &str) -> El {
    row().w_full().px(space::S).pt(space::M).pb(space::XS).child(text(name.to_owned()).font(theme::head(k)).color(k.c.text_faint))
}

fn nav_row(s: &State, k: &Kit, screen: Screen) -> El {
    let current = s.screen == screen;
    // With an item open the item's nested row carries the fill, and the screen's keeps only its
    // weight; a run has no nested row.
    let filled = current && !(has_open(s, screen) && nests(screen));
    let (ink, font) = if current { (k.c.text_base, k.ty.ui_medium) } else { (k.c.text_muted, k.ty.ui) };
    let mut r = ring(k, row())
        .key(screen.key())
        .label(screen.title())
        .focusable(true)
        .focus_selected(current)
        .w_full()
        .h(size::ROW)
        .px(space::S)
        .gap(9.0)
        .items_center()
        .radius(k.radius.md)
        .fill(if filled { k.c.layer_02 } else { k.c.bg_base })
        .on_press(Command::Go(screen).press())
        .help(Command::Go(screen).name(s))
        .help_keys(Command::Go(screen).shown_caps(s))
        .child(icon(glyph(screen), size::ICON).color(ink).a11y_hidden())
        .child(text(screen.title()).font(font).color(ink).truncate().grow(1.0).shrink().a11y_hidden());
    if current {
        r = r.current(Current::Page);
    }
    if filled { r } else { k.interactive_with(r, k.c.layer_01, k.c.layer_02) }
}

fn nests(screen: Screen) -> bool {
    matches!(screen, Screen::Chat | Screen::Connections | Screen::Environments)
}

fn nested(s: &State, k: &Kit, screen: Screen) -> Option<El> {
    match screen {
        Screen::Chat => chat::nested(s, k),
        Screen::Connections => connections::nested(s, k),
        Screen::Environments => environments::nested(s, k),
        _ => None,
    }
}

/// `k` is the sidebar's kit.
pub fn sidebar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    // The rows activate as the arrows reach them, as a source list's do; a screen's own items are a
    // list of their own inside it, which arrows only move through.
    let mut list = col().key("sidebar-list").role("list").label("Screens").focus_group().focus_follows().w_full();
    for (name, screens) in SECTIONS {
        list = list.child(head(k, name));
        for screen in screens {
            list = list.child(nav_row(s, k, screen));
            if s.screen == screen {
                list = list.children(nested(s, k, screen));
            }
        }
    }
    let scroll = col().key("sidebar-scroll").w_full().grow(1.0).min_h(0.0).px(space::S).pb(space::M).scroll(ScrollSpec::default()).child(list).children(running(s, k));
    col().key("sidebar").w_full().h_full().min_h(0.0).child(row().w_full().px(space::S).child(theme::lockup(k))).child(find(s, k)).child(scroll).child(gateway(s, k, layer))
}

/// The row under the lockup that opens the palette, with the keys that open it from anywhere.
fn find(s: &State, k: &Kit) -> El {
    let open = Command::Palette;
    let r = ring(k, row())
        .key("palette-open")
        .role("button")
        .label(open.name(s))
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(size::ROW)
        .px(space::S)
        .gap(9.0)
        .items_center()
        .radius(k.radius.md)
        .on_press(open.press())
        .child(icon(&icons::SEARCH, size::ICON).color(k.c.text_muted).a11y_hidden())
        .child(text(open.name(s)).font(k.ty.ui).color(k.c.text_muted).truncate().grow(1.0).shrink().a11y_hidden())
        .children(ui::keycap(k, &open.shown_caps(s)));
    let r = match open.spoken() {
        Some(keys) => r.shortcut_hint(keys),
        None => r,
    };
    row().w_full().px(space::S).pt(10.0).pb(6.0).child(k.interactive_with(r, k.c.layer_01, k.c.layer_02))
}

fn running(s: &State, k: &Kit) -> Option<El> {
    let line = jobs::activity_line(s)?;
    let rows = s.jobs.jobs.iter().filter(|j| j.running()).map(|j| jobs::activity_row(k, j));
    Some(col().key("running").role("group").label(format!("Running: {line}")).w_full().child(head(k, "Running")).children(rows))
}

fn gateway(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let say = gateway_says(s, k);
    let failed = matches!(s.gw.phase, Phase::Failed(_));
    let mark = if say.hollow { ui::dot_hollow(say.tone) } else { ui::dot(say.tone) };
    let mut words = col().grow(1.0).shrink().min_w(0.0).child(text(say.head).font(TextStyle { line_height: 18.0, ..k.ty.ui }).color(k.c.text_base).truncate().key("gw-status"));
    if let Some(under) = say.under {
        words = words.child(text(under).font(k.ty.text_xsmall).color(k.c.text_faint).truncate().selectable(failed).key("gw-detail"));
    }
    let mut line = row().w_full().gap(9.0).items_center().child(mark.a11y_hidden()).child(words);
    let mut foot = col().key("gw-foot").w_full().pl(space::L).pr(space::S).py(9.0).gap(space::XS).border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak);
    match &s.gw.phase {
        Phase::Running => line = line.child(button::icon_command(&icons::PAUSE, s, k, &Command::Gateway).key("gw-pause")),
        Phase::Paused => line = line.child(button::command(Look::Secondary, "Resume", s, k, &Command::Gateway).build(k).key("gw-resume")),
        Phase::Starting | Phase::Failed(_) => {}
    }
    if failed {
        if let Some(help) = say.help {
            // A kit tooltip rather than `El::help`: the fix shows as soon as the pointer is on the
            // icon. Keyboard users find the same fix on Connections.
            let info =
                icon(&icons::ABOUT, 14.0).color(k.c.icon_faint).key("gw-help").label("How to fix it").description(help.clone()).on_hover_change(|s: &mut State, on, _: &mut Tx| s.gw_help_hover = on);
            let style = theme::tooltip(k).padding(10.0, 8.0).max_width(280.0).font(k.ty.ui);
            line = line.child(Tooltip::new("gw-tip").trigger(info).label(help).placement(Placement::TopStart).open(s.gw_help_hover).render(&style, layer));
        }
        // Under the words, which start past the dot.
        let actions = row()
            .pl(7.0)
            .gap(space::XS)
            .child(button::command(Look::Secondary, "Retry", s, k, &Command::Gateway).build(k).key("gw-resume"))
            .child(button::command(Look::Quiet, "Settings", s, k, &Command::Settings(screens::settings::Tab::Gateway)).build(k).key("gw-settings"));
        foot = foot.child(line).child(actions);
    } else {
        foot = foot.child(line);
    }
    foot
}

/// What the tray's Pause does.
pub(crate) fn pause_gateway(s: &mut State) {
    s.net(
        |b| {
            b.pause_gateway();
            Ok(())
        },
        |s, _, _| {
            s.refresh_gateway_info();
            if s.screen == Screen::Connections {
                connections::refresh(s);
            }
        },
    );
}

pub(crate) fn crumbs(s: &State) -> Crumbs {
    match s.screen {
        Screen::Chat => chat::crumbs(s),
        Screen::Connections => connections::crumbs(s),
        Screen::Environments => environments::crumbs(s),
        Screen::Runs => runs::crumbs(s),
        Screen::Settings | Screen::About => Crumbs::screen(s.screen.title()),
    }
}

/// The title band's content: where the screen is, each place above it a link that goes up. `k` is
/// the content's kit.
pub fn band(s: &State, k: &Kit) -> El {
    let Crumbs { key, trail, step } = crumbs(s);
    let last = trail.len().saturating_sub(1);
    // The link Escape goes to: the one just above where the screen is.
    let up = last.checked_sub(1);
    let mut r = row().key(key).gap(space::HAIR).items_center().shrink().min_w(0.0);
    for (i, crumb) in trail.into_iter().enumerate() {
        let part = row().h(size::CONTROL).px(9.0).items_center().radius(k.radius.md);
        r = r.child(match crumb.link {
            // A pointer-only hover group whose text takes the ink while lit, so Rune draws the hover
            // with no state of the app's.
            Some((key, h)) => ring(k, if up == Some(i) { part.help(Command::Up.name(s)).help_keys(Command::Up.shown_caps(s)) } else { part })
                .key(key)
                .role("link")
                .label(crumb.label.clone())
                .focusable(true)
                .press_on_return()
                .cursor(rune::Cursor::Pointer)
                .hover_group_pointer()
                .hover(k.c.layer_02)
                .on_press(h)
                .child(text(crumb.label).font(k.ty.ui).color(k.c.text_muted).group_color(k.c.text_base)),
            None => part.shrink().min_w(0.0).max_w(460.0).current(Current::Location).child(text(crumb.label).font(k.ty.ui_medium).color(k.c.text_base).truncate()),
        });
        if i < last {
            r = r.child(text("/").font(k.ty.ui).color(k.c.text_faint).a11y_hidden());
        }
    }
    if step.is_some() {
        let previous = button::icon_command(&icons::UP, s, k, &Command::Previous).key("crumb-previous");
        let next = button::icon_command(&icons::DOWN, s, k, &Command::Next).key("crumb-next");
        r = r.child(row().pl(space::XS).child(previous).child(next));
    }
    r
}

/// What needs saying whatever the screen: the gateway's problems, then the app's notice. A file
/// moved aside is over once it happened, so its line has Dismiss; saving off or failing lasts, so
/// its line stays until the gateway reports it no more.
pub fn lines(s: &State, k: &Kit) -> Option<El> {
    let mut lines = Vec::new();
    let mut moved = 0;
    let dismiss = |key: String, h: TxHandler| button::quiet("Dismiss").on_press(h).build(k).key(key);
    let line = |key: String, words: El, dismiss: Option<El>| row().key(key).w_full().gap(space::S).items_start().child(col().grow(1.0).shrink().w(0.0).py(3.0).child(words)).children(dismiss);
    for p in &s.gw.problems {
        let text = problem_text(p);
        match p {
            GatewayProblem::MovedAside { moved_to, .. } => {
                let key = format!("gw-moved-{moved}");
                moved += 1;
                if s.gw_dismissed.contains(moved_to) {
                    continue;
                }
                let dismissed = moved_to.clone();
                let forget = (move |s: &mut State| {
                    s.gw_dismissed.insert(dismissed.clone());
                })
                .into_tx_handler();
                lines.push(line(key.clone(), ui::warning(k, &text), Some(dismiss(format!("{key}-dismiss"), forget))));
            }
            GatewayProblem::NotSaving { .. } => lines.push(line("gw-not-saving".into(), ui::error(k, &text), None)),
            GatewayProblem::SaveFailed { .. } => lines.push(line("gw-save-failed".into(), ui::error(k, &text), None)),
            GatewayProblem::ServedNotSaved { .. } => lines.push(line("gw-served-not-saved".into(), ui::error(k, &text), None)),
        }
    }
    if let Some(n) = &s.notice {
        lines.push(line("notice".into(), ui::error(k, n), Some(dismiss("notice-dismiss".into(), (|s: &mut State| s.notice = None).into_tx_handler()))));
    }
    (!lines.is_empty()).then(|| col().key("lines").w_full().px(size::INSET).pb(space::S).gap(space::XS).children(lines))
}

fn problem_text(p: &GatewayProblem) -> String {
    match p {
        GatewayProblem::MovedAside { file, moved_to, error } => format!(
            "Mirage couldn't read your saved connections and rules ({error}), so it started without them and moved the file to {moved_to}. To get them back, quit Mirage, repair that file and move it back to {file}, replacing what was saved since."
        ),
        GatewayProblem::NotSaving { file, error, move_error } => format!(
            "Mirage couldn't read your saved connections and rules from {file} ({error}) or move the file aside ({move_error}), so it started without them and won't save changes. Move that file out of the way, then quit and reopen Mirage."
        ),
        GatewayProblem::SaveFailed { file, error } => {
            format!(
                "Mirage couldn't save your connections and rules to {file} ({error}), so changes since its last save are lost when the gateway restarts or Mirage quits. It tries again with your next change."
            )
        }
        GatewayProblem::ServedNotSaved { file, error } => format!(
            "Mirage couldn't save which planted pages your clients have read to {file} ({error}), so a client that asks for a planted page gets a failed fetch: a page left in its cache would outlive what Mirage knows of it. It tries again with the next planted page."
        ),
    }
}
