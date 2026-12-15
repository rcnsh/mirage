//! The window: sidebar navigation, the connection bar, and the current screen. Also how the app
//! starts (`build`), so `main` and the integration tests build the same app.

use std::time::Duration;

use rune::{AppSpec, Chrome, Cx, El, Tx, col, row, text};
use rune_kit::shell::{Sidebar, SidebarRow, SplitView, Toolbar};
use rune_kit::{Button, ButtonVariant, Kit};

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
    let main = col()
        .key("main")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(k.c.page)
        .child(connection_bar(s, &k))
        .child(col().key("screen").w_full().grow(1.0).min_h(0.0).child(screen));
    let split = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut State| &mut s.sidebar, nav(s, &k))
        .toolbar(Toolbar::new().title(s.screen.title()))
        .titlebar_inset(cx.titlebar_inset())
        .build(&k);
    rune_kit::root(split, layer)
}

fn nav(s: &State, k: &Kit) -> El {
    let mut sb = Sidebar::new().label("mirage");
    for screen in Screen::ALL {
        sb = sb.child(
            SidebarRow::new(screen.title())
                .selected(s.screen == screen)
                .on_select(move |s: &mut State, _: &mut Tx| s.enter(screen))
                .build(k)
                .key(screen.key()),
        );
    }
    sb.build(k)
}

fn connection_bar(s: &State, k: &Kit) -> El {
    let (color, status) = match &s.conn {
        Conn::Up => (k.c.success.icon, "connected".to_owned()),
        Conn::Unknown => (k.c.icon_faint, if s.online() { "connecting…".to_owned() } else { "offline preview".to_owned() }),
        Conn::Down(_) => (k.c.danger.icon, "not reachable".to_owned()),
    };
    let mut bar = col().key("conn-bar").w_full().px(16.0).py(8.0).gap(6.0).fill(k.c.bg_base).border(1.0, k.c.border_weak).child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(ui::dot(color))
            .child(text("Daemon").font(k.ty.ui_medium).color(k.c.text_base))
            .child(text(s.url.clone()).font(k.ty.mono).color(k.c.text_muted).selectable(true))
            .child(ui::faint(k, status))
            .child(ui::spacer())
            .child(Button::new("Retry").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.load_all()).build(k).key("conn-retry")),
    );
    if let Conn::Down(why) = &s.conn {
        bar = bar.child(ui::warning(
            k,
            &format!("{why}\nStart it in the mirage-harness repo with `uv run mirage serve` (or `mirage serve` where it's installed), then Retry. Point the app elsewhere with MIRAGE_URL."),
        ));
    }
    if s.token_missing {
        bar = bar.child(ui::warning(
            k,
            &format!("No control token: {} doesn't exist and MIRAGE_TOKEN isn't set. `mirage serve` writes the file the first time it runs.", s.token_hint),
        ));
    }
    if let Some(n) = &s.notice {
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
    let spec = AppSpec { scenes: SCENES, on_key: Some(on_key), min_size: Some((900.0, 560.0)), ..AppSpec::without_init("mirage", (1280.0, 800.0), view) };
    let app = rune::App::new(spec);
    let handle = app.handle();
    let bridge = Bridge::new(client, handle.clone());
    let ready = bridge.clone();
    app.init(move || State::new(Some(bridge)))
        .chrome(Chrome { full_size_content: true, traffic_lights: Some((16.0, 18.0)), drag_regions: true })
        .on_ready(move |_| {
            ready.post(|s, _| {
                s.load_all();
                true
            });
            let ticker = ready.clone();
            let _ = std::thread::Builder::new().name("mirage-tick".into()).spawn(move || loop {
                std::thread::sleep(Duration::from_secs(1));
                ticker.post(|s, _| s.on_tick());
            });
        })
}
