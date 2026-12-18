//! The window: sidebar navigation, the gateway bar, and the current screen. Also how the app
//! starts (`build`), so `main` and the integration tests build the same app.

use std::time::Duration;

use rune::{AppSpec, Chrome, Cx, El, Tx, row, text};
use rune_kit::shell::{Sidebar, SidebarRow, SplitView, Toolbar};
use rune_kit::{Button, ButtonVariant, Kit, Placement, Tooltip, TooltipAppearance, TooltipStyle};

use crate::backend::Backend;
use crate::backend::gateway::{GatewayFailure, Phase};
use crate::bridge::Bridge;
use crate::scenes::SCENES;
use crate::screens;
use crate::settings::OnClose;
use crate::state::{Screen, State};
use crate::theme;
use crate::ui;
use mirage_gateway::GatewayProblem;

/// Wide enough for the longest screen name ("Environments") at the default text size.
const TITLE_WIDTH: f32 = 160.0;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let k = theme::content(dark);
    let fk = theme::frame(dark);
    let mut layer: Vec<El> = Vec::new();
    let screen = match s.screen {
        Screen::Chat => screens::chat::view(s, &k, &mut layer),
        Screen::Connections => screens::connections::view(s, &k, &mut layer),
        Screen::Runs => screens::runs::view(s, &k, &mut layer),
        Screen::Environments => screens::environments::view(s, &k, &mut layer),
        Screen::Settings => screens::settings::view(s, &k, &mut layer),
        Screen::About => screens::about::view(s, &k),
    };
    ui::context::view(s, &k, &mut layer);
    screens::run_sheet::view(s, &k, &mut layer);
    let main = rune::col().key("main").w_full().h_full().min_h(0.0).fill(k.c.page).child(gateway_bar(s, &k, &mut layer)).child(rune::col().key("screen").w_full().grow(1.0).min_h(0.0).child(screen));
    // The title crossfades in a fixed-width box. Each screen's name is its own layer, keyed by
    // the screen and pinned over the whole box, so the old name fades out where it stood while
    // the new one fades in (the default enter and exit fade). A plain text in the toolbar's
    // centre slot made the slot resize to each name's width and spring there, sliding the
    // title back and forth on every switch.
    let name = text(s.screen.title()).font(theme::display(fk.ty.ui_medium)).color(fk.c.text_base).truncate();
    let layer_of_name = row().key(format!("title-{}", s.screen.key())).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).min_w(0.0).center().child(name);
    let title = row().key("title").w(fk.text_size(TITLE_WIDTH)).h_full().min_w(0.0).shrink().child(layer_of_name);
    let split = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut State| &mut s.sidebar, nav(s, &fk))
        .toolbar(Toolbar::new().center(title).label(s.screen.title()))
        .titlebar_inset(cx.titlebar_inset())
        .build(&fk);
    rune_kit::root(split, layer)
}

fn nav(s: &State, k: &Kit) -> El {
    let mut sb = Sidebar::new().label("Mirage").header(theme::lockup(k));
    for screen in Screen::ALL {
        sb = sb.child(SidebarRow::new(screen.title()).selected(s.screen == screen).on_select(move |s: &mut State, _: &mut Tx| s.enter(screen)).build(k).key(screen.key()));
    }
    sb.build(k)
}

/// The gateway's state in one line; when it isn't running, why, and the fix on hover.
fn gateway_bar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let (color, status, help) = gateway_status(s, k);
    let failed = matches!(s.gw.phase, Phase::Failed(_));
    let mut line = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(ui::dot(color))
        .child(text("Gateway").font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(status).font(k.ty.ui).color(if failed { k.c.text_base } else { k.c.text_muted }).shrink().truncate().selectable(true).key("gw-status"));
    if let Some(help) = help {
        // A kit tooltip rather than `El::help`: AppKit's hover delay is too long here.
        // Hovering shows the fix; a screen reader reads it as the icon's description. (Keyboard
        // users find the same fix in full on Connections, with Retry and Settings.)
        let icon = rune::icon(&rune_kit::glyphs::INFO, 14.0)
            .color(k.c.icon_faint)
            .key("gw-help")
            .label("How to fix it")
            .description(help.clone())
            .on_hover_change(|s: &mut State, on, _: &mut Tx| s.gw_help_hover = on);
        let style = TooltipStyle::from_kit(k, TooltipAppearance::Large).padding(10.0, 8.0).max_width(280.0).font(k.ty.ui);
        line = line.child(Tooltip::new("gw-tip").trigger(icon).label(help).placement(Placement::BottomStart).open(s.gw_help_hover).render(&style, layer));
    }
    line = line.child(ui::spacer());
    // What is running anywhere (runs, recordings, browsers), listed on a press.
    if let Some(activity) = screens::jobs::activity(s, k, layer) {
        line = line.child(activity);
    }
    // Ghost, as every button on the bar is: the bar's shortcut to the fix, whose primary (Contrast)
    // Retry is on Connections beside the failure in full (`connections::gateway_down`).
    if matches!(s.gw.phase, Phase::Paused | Phase::Failed(_)) {
        line = line.child(Button::new(if failed { "Retry" } else { "Resume" }).variant(ButtonVariant::Ghost).on_press(|s: &mut State| resume_gateway(s)).build(k).key("gw-resume"));
    }
    if failed {
        line = line.child(Button::new("Settings").variant(ButtonVariant::Ghost).on_press(|s: &mut State| screens::settings::open(s, screens::settings::Tab::Gateway)).build(k).key("gw-settings"));
    }
    let mut bar =
        rune::col().key("gw-bar").w_full().px(theme::space::L).py(theme::space::S).gap(theme::space::S).fill(k.c.bg_base).border(1.0, k.c.border_weak).child(line).children(problem_rows(s, k));
    if let Some(n) = &s.notice {
        bar = bar.child(
            row()
                .key("notice")
                .w_full()
                .gap(8.0)
                .items_center()
                .child(rune::col().grow(1.0).shrink().child(ui::error(k, n)))
                .child(Button::new("Dismiss").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.notice = None).build(k).key("notice-dismiss")),
        );
    }
    bar
}

/// What went wrong with `gateway.json`, a row each under the gateway line. A file moved aside is
/// over once it happened, so its row has Dismiss, like a notice; saving off or failing lasts while
/// it is so, so its row stays until the gateway reports it no more.
fn problem_rows(s: &State, k: &Kit) -> Vec<El> {
    let mut rows = Vec::new();
    let mut moved = 0;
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
                let dismiss = Button::new("Dismiss").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| {
                    s.gw_dismissed.insert(dismissed.clone());
                });
                rows.push(
                    row().key(key.clone()).w_full().gap(8.0).items_center().child(rune::col().grow(1.0).shrink().child(ui::warning(k, &text))).child(dismiss.build(k).key(format!("{key}-dismiss"))),
                );
            }
            GatewayProblem::NotSaving { .. } => rows.push(row().key("gw-not-saving").w_full().child(ui::error(k, &text))),
            GatewayProblem::SaveFailed { .. } => rows.push(row().key("gw-save-failed").w_full().child(ui::error(k, &text))),
            GatewayProblem::ServedNotSaved { .. } => rows.push(row().key("gw-served-not-saved").w_full().child(ui::error(k, &text))),
        }
    }
    rows
}

/// What a `gateway.json` problem means for the user, and what they can do about it.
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
            "Mirage couldn't save which planted pages your clients have read to {file} ({error}). If the gateway restarts before that save lands, restart your Claude Code clients too before you trust a comparison: one could still hold a planted page in its cache. It tries again with the next planted page."
        ),
    }
}

/// The dot's colour, the status, and when it isn't running, how to fix it.
pub(crate) fn gateway_status(s: &State, k: &Kit) -> (rune::Color, String, Option<String>) {
    let g = &s.gw;
    match &g.phase {
        Phase::Running => (k.c.success.icon, g.summary(), None),
        Phase::Starting => (k.c.icon_faint, "starting…".into(), None),
        Phase::Paused => (k.c.icon_faint, "paused".into(), Some(format!("Clients pointed at the gateway get no answer until you resume it. Resume here or from {}.", crate::tray::TRAY))),
        Phase::Failed(why) => {
            let help = match why {
                GatewayFailure::PortInUse(_) => "Another program (another Mirage, or `mirage serve`) listens there. Pick other ports in Settings, or stop that program and press Retry.",
                GatewayFailure::Other(_) => "Fix it in Settings (ports, upstream), then press Retry.",
            };
            (k.c.danger.icon, format!("not running: {why}"), Some(help.to_owned()))
        }
    }
}

pub(crate) fn resume_gateway(s: &mut State) {
    s.net(
        |b| Ok(b.start_gateway()),
        |s, _, started| {
            // The bar says why it didn't start, from the gateway's state.
            s.refresh_gateway_info();
            if matches!(started, Ok(Ok(()))) && s.screen == Screen::Connections {
                screens::connections::refresh(s);
            }
        },
    );
}

fn on_key(s: &mut State, ev: &rune::KeyEvent, _tx: &mut Tx) -> bool {
    if rune_kit::shell::is_sidebar_toggle(ev) {
        s.sidebar.toggle();
        return true;
    }
    false
}

/// Closing the window: quit, or keep running in the menu bar (without the Dock icon unless
/// Settings says to keep it).
fn on_close(s: &mut State, tx: &mut Tx) {
    if rune::quitting() {
        return;
    }
    let general = &s.settings.saved.general;
    if general.on_close == OnClose::Quit {
        tx.quit();
        return;
    }
    if !general.dock_while_closed
        && let Some(app) = s.bridge.as_ref().and_then(|b| b.app.as_ref())
    {
        app.set_dock_icon(false);
    }
}

/// The Dock icon clicked (or the app opened again): show the window with the Dock icon.
fn on_reopen(s: &mut State, _visible: bool, _tx: &mut Tx) -> bool {
    if let Some(app) = s.bridge.as_ref().and_then(|b| b.app.as_ref()) {
        app.set_dock_icon(true);
    }
    false
}

/// Quitting stops jobs, Inspect View and the gateway off the UI thread.
fn on_quit_cleanup(s: &mut State, cleanup: rune::QuitCleanup, _tx: &mut Tx) {
    let Some(b) = s.backend().cloned() else {
        cleanup.finish();
        return;
    };
    // A Settings edit still waiting out its quiet ticks.
    let pending = crate::screens::settings::pending(s);
    std::thread::spawn(move || {
        if let Some(p) = pending {
            let _ = b.save_settings_for_quit(p);
        }
        b.shutdown();
        cleanup.finish();
    });
}

/// The app on `backend` (None: offline, for scenes and screenshots). Workers report through an
/// `AppHandle`; once a window is up it loads everything and starts the one-second ticker.
pub fn build(backend: Option<Backend>) -> rune::App<State> {
    let spec =
        AppSpec { scenes: SCENES, on_key: Some(on_key), min_size: Some((900.0, 560.0)), fonts: theme::FONTS, families: theme::FAMILIES, ..AppSpec::without_init("Mirage", (1280.0, 800.0), view) };
    // A bundled app gets its icon from the bundle; this gives `cargo run` the same one.
    let _ = rune::set_app_icon(include_bytes!("../assets/icon.png").as_slice());
    let app = rune::App::new(spec);
    let Some(backend) = backend else {
        return app.init(|| State::new(None)).chrome(chrome());
    };
    let handle = app.handle();
    let bridge = Bridge::new(backend, handle);
    let ready = bridge.clone();
    app.init(move || State::new(Some(bridge))).chrome(chrome()).keep_running().on_close(on_close).on_reopen(on_reopen).on_quit_cleanup(Duration::from_secs(15), on_quit_cleanup).on_ready(move |_| {
        ready.post(|s, _| {
            s.load_all();
            true
        });
        let ticker = ready.clone();
        let started = std::thread::Builder::new().name("mirage-tick".into()).spawn(move || {
            // The first start (shell environment, keys, gateway) finishes after the window
            // opens: reload once it has, so lists read the final folders and keys.
            let mut started = ticker.backend.started();
            loop {
                // Each second; until the first start is done, as soon as it is.
                let now = if started {
                    std::thread::sleep(Duration::from_secs(1));
                    true
                } else {
                    ticker.backend.wait_started(Duration::from_secs(1))
                };
                let just_started = now && !started;
                started = now;
                ticker.post(move |s, tx| {
                    if just_started {
                        s.load_all();
                        if let Some(b) = s.backend().cloned() {
                            screens::settings::refresh_from(&mut s.settings, &b);
                        }
                    }
                    let problems = s.gw.problems.len();
                    let changed = s.on_tick();
                    if s.gw.problems.len() != problems {
                        // A problem row comes or goes under the gateway line: glide, as a notice does.
                        tx.animated();
                    }
                    changed || just_started
                });
            }
        });
        // Work a settings change put off (a gateway restart, a new chat service) lands when the
        // last running chat turn ends: the engine says so, and Settings and the top bar follow
        // then, not at the next tick.
        let follower = ready.clone();
        let following = std::thread::Builder::new().name("mirage-landed".into()).spawn(move || {
            let mut seen = follower.backend.landed();
            loop {
                if let Some(now) = follower.backend.wait_landed(seen, Duration::from_secs(3600)) {
                    seen = now;
                    follower.post(|s, _| {
                        screens::settings::landed(s);
                        true
                    });
                }
            }
        });
        if let Err(e) = following {
            // Settings then keeps its note about put-off work until the next change; the tick still shows the gateway.
            eprintln!("mirage: no thread to follow settings changes that were put off: {e}");
        }
        if let Err(e) = started {
            // Nothing refreshes on its own without it; what the user does still works.
            let why = format!("Mirage couldn't start its one-second refresh ({e}), so lists update only when you act on them. Restart Mirage to get it back.");
            eprintln!("mirage: {why}");
            ready.post(move |s, tx| {
                s.show_notice(tx, why);
                true
            });
        }
    })
}

fn chrome() -> Chrome {
    Chrome { full_size_content: true, traffic_lights: Some((16.0, 18.0)), drag_regions: true }
}
