//! The window: sidebar navigation, the connection bar, and the current screen. Also how the app
//! starts (`build`), so `main` and the integration tests build the same app.

use std::time::Duration;

use rune::{AppSpec, Chrome, Cx, El, Tx, col, row, text};
use rune_kit::shell::{Sidebar, SidebarRow, SplitView, Toolbar};
use rune_kit::{Button, ButtonVariant, Kit, Tooltip};

use crate::api::Client;
use crate::bridge::Bridge;
use crate::scenes::SCENES;
use crate::screens;
use crate::state::{Conn, Screen, State};
use crate::ui;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = Kit::neutral(cx.system_dark()).with_fill_fields(true);
    let mut layer: Vec<El> = Vec::new();
    let screen = match s.screen {
        Screen::Chat => screens::chat::view(s, &k, &mut layer),
        Screen::Gateway => screens::gateway::view(s, &k, &mut layer),
        Screen::Runs => screens::runs::view(s, &k),
        Screen::Builder => screens::builder::view(s, &k),
        Screen::Launcher => screens::launcher::view(s, &k),
    };
    let main = col().key("main").w_full().h_full().min_h(0.0).fill(k.c.page).child(connection_bar(s, &k, &mut layer)).child(col().key("screen").w_full().grow(1.0).min_h(0.0).child(screen));
    let split = SplitView::new(main).sidebar(&s.sidebar, |s: &mut State| &mut s.sidebar, nav(s, &k)).toolbar(Toolbar::new().title(s.screen.title())).titlebar_inset(cx.titlebar_inset()).build(&k);
    rune_kit::root(split, layer)
}

fn nav(s: &State, k: &Kit) -> El {
    let mut sb = Sidebar::new().label("Mirage");
    for screen in Screen::ALL {
        sb = sb.child(SidebarRow::new(screen.title()).selected(s.screen == screen).on_select(move |s: &mut State, _: &mut Tx| s.enter(screen)).build(k).key(screen.key()));
    }
    sb.build(k)
}

fn connection_bar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let (color, status, help) = conn_status(s, k);
    let mut line = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(ui::dot(color))
        .child(text("Daemon").font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(s.url.clone()).font(k.ty.mono).color(k.c.text_muted).selectable(true))
        .child(text(status).font(k.ty.ui).color(if help.is_some() { k.c.text_base } else { k.c.text_muted }));
    if let Some(help) = help {
        // A kit tooltip rather than `El::help`: AppKit's hover delay is too long for the one place
        // that says how to fix things, and a click keeps it open.
        let icon = rune::icon(&rune_kit::glyphs::INFO, 14.0)
            .color(k.c.icon_faint)
            .key("conn-help")
            .on_hover_change(|s: &mut State, on, _: &mut Tx| s.conn_help_hover = on)
            .on_press(|s: &mut State| s.conn_help_pinned = !s.conn_help_pinned);
        line = line.child(Tooltip::new("conn-tip").trigger(icon).text(k, help).open(s.conn_help_hover || s.conn_help_pinned).build(k, layer));
    }
    line = line.child(ui::spacer()).child(Button::new("Retry").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.load_all()).build(k).key("conn-retry"));
    let mut bar = col().key("conn-bar").w_full().px(16.0).py(8.0).gap(6.0).fill(k.c.bg_base).border(1.0, k.c.border_weak).child(line);
    if let Some(n) = s.notice.as_ref().filter(|n| !crate::api::is_connection_error(n)) {
        bar = bar.child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(col().grow(1.0).shrink().child(ui::error(k, n)))
                .child(Button::new("Dismiss").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.notice = None).build(k).key("notice-dismiss")),
        );
    }
    bar
}

/// The connection's dot colour and status, and when something is wrong, how to fix it (shown on
/// hover, so the bar stays one line).
fn conn_status(s: &State, k: &Kit) -> (rune::Color, &'static str, Option<String>) {
    let token = || format!("The app reads its token from MIRAGE_TOKEN, else {}, which the daemon writes the first time it runs.", s.token_hint);
    match &s.conn {
        Conn::Down(why) if why.starts_with("401") => (k.c.danger.icon, "Refused the token", Some(format!("The daemon doesn't accept this app's token. {}", token()))),
        Conn::Down(_) => (
            k.c.danger.icon,
            "Not running",
            Some("Start the daemon with `mirage serve`. The app connects by itself within a few seconds. To use a daemon at another address, set MIRAGE_URL.".to_owned()),
        ),
        _ if s.token_missing => (k.c.warning.icon, "No token", Some(format!("No control token found. {}", token()))),
        Conn::Up => (k.c.success.icon, "Connected", None),
        Conn::Unknown if s.online() => (k.c.icon_faint, "Connecting…", None),
        Conn::Unknown => (k.c.icon_faint, "Offline preview", None),
    }
}

fn on_key(s: &mut State, ev: &rune::KeyEvent, _tx: &mut Tx) -> bool {
    if rune_kit::shell::is_sidebar_toggle(ev) {
        s.sidebar.toggle();
        return true;
    }
    false
}

/// The app wired to the daemon at `client`: workers report through an `AppHandle`, and once a
/// window is up it loads everything and starts the one-second ticker.
pub fn build(client: Client) -> rune::App<State> {
    let spec = AppSpec { scenes: SCENES, on_key: Some(on_key), min_size: Some((900.0, 560.0)), ..AppSpec::without_init("Mirage", (1280.0, 800.0), view) };
    // A bundled app gets its icon from the bundle; this gives `cargo run` the same one.
    let _ = rune::set_app_icon(include_bytes!("../assets/icon.png").as_slice());
    let app = rune::App::new(spec);
    let handle = app.handle();
    let bridge = Bridge::new(client, handle.clone());
    let ready = bridge.clone();
    app.init(move || State::new(Some(bridge))).chrome(Chrome { full_size_content: true, traffic_lights: Some((16.0, 18.0)), drag_regions: true }).on_ready(move |_| {
        ready.post(|s, _| {
            s.load_all();
            true
        });
        let ticker = ready.clone();
        let _ = std::thread::Builder::new().name("mirage-tick".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                ticker.post(|s, _| s.on_tick());
            }
        });
    })
}
