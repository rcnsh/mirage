//! The window: the shell around the current screen, built from the content's and the sidebar's kits.
//! Also how the app starts (`build`), so `main` and the integration tests build the same app.

use std::time::Duration;

use rune::{AppSpec, Chrome, Cx, El, Tx, el};
use rune_kit::Kit;
use rune_kit::shell::{SidebarToggle, SplitView, Toolbar};

use crate::backend::Backend;
use crate::backend::gateway::{GatewayFailure, Phase};
use crate::bridge::Bridge;
use crate::commands;
use crate::scenes::SCENES;
use crate::screens;
use crate::settings::OnClose;
use crate::shell;
use crate::state::{Screen, State};
use crate::theme;

/// Kept free at the band's end: Windows draws its caption buttons there.
const BAND_END: f32 = 140.0;
/// Where the band's trail starts with the sidebar open; the toolbar pads 12 of it itself.
const BAND_START: f32 = 23.0;
const TOOLBAR_PAD: f32 = 12.0;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = s.settings.appearance.dark(cx.system_dark());
    let k = theme::content(dark);
    let fk = theme::frame(dark);
    // Every `El::help` is drawn by Rune in the kit tooltip's look, on every platform.
    cx.help_look(theme::help_look(&k));
    let mut layer: Vec<El> = Vec::new();
    let screen = match s.screen {
        Screen::Chat => screens::chat::view(s, &k, &mut layer),
        Screen::Connections => screens::connections::view(s, &k, &mut layer),
        Screen::Runs => screens::runs::view(s, &k, &mut layer),
        Screen::Environments => screens::environments::view(s, &k, &mut layer),
        Screen::Settings => screens::settings::view(s, &k, &mut layer),
        Screen::About => screens::about::view(s, &k),
    };
    crate::ui::context::view(s, &k, &mut layer);
    screens::run_sheet::view(s, &k, &mut layer);
    crate::ui::palette::view(s, &k, &mut layer);
    let main = rune::col().key("main").w_full().h_full().min_h(0.0).children(shell::lines(s, &k)).child(rune::col().key("screen").w_full().grow(1.0).min_h(0.0).child(screen));
    let lead = if s.sidebar.is_open() { BAND_START - TOOLBAR_PAD } else { 0.0 };
    let band = Toolbar::new().label(s.screen.title()).leading(shell::band(s, &k).ml(lead)).trailing(el().w(BAND_END - TOOLBAR_PAD).a11y_hidden());
    let split = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut State| &mut s.sidebar, shell::sidebar(s, &fk, &mut layer))
        .sidebar_padding(0.0, 0.0)
        .sidebar_toggle(SidebarToggle::new())
        .toolbar(band)
        .toolbar_in_panel()
        .flat_main(true)
        .titlebar_inset(cx.titlebar_inset())
        .build(&theme::shell(dark));
    rune_kit::root(split, layer)
}

/// What the gateway's line says: a dot's colour (hollow while it answers nothing), the state, what
/// goes under it, and how to fix it where something is wrong.
pub(crate) struct GatewaySays {
    pub tone: rune::Color,
    pub hollow: bool,
    pub head: String,
    pub under: Option<String>,
    pub help: Option<String>,
}

pub(crate) fn gateway_says(s: &State, k: &Kit) -> GatewaySays {
    let g = &s.gw;
    match &g.phase {
        Phase::Running => {
            let proxy = g.proxy_port.map_or_else(|| "no proxy".to_owned(), |p| format!("proxy :{p}"));
            let armed = match g.armed {
                0 => String::new(),
                1 => " · 1 rule armed".to_owned(),
                n => format!(" · {n} rules armed"),
            };
            GatewaySays { tone: k.c.success.icon, hollow: false, head: format!("Running on :{}", g.port), under: Some(format!("{proxy}{armed}")), help: None }
        }
        Phase::Starting => GatewaySays { tone: k.c.icon_faint, hollow: true, head: "Starting…".into(), under: None, help: None },
        Phase::Paused => GatewaySays {
            tone: k.c.warning.icon,
            hollow: true,
            head: "Gateway paused".into(),
            under: Some("Not answering".into()),
            help: Some(format!("Clients pointed at the gateway get no answer until you resume it. Resume here or from {}.", crate::tray::TRAY)),
        },
        Phase::Failed(why) => {
            let help = match why {
                GatewayFailure::PortInUse(_) => "Another program (another Mirage, or `mirage serve`) listens there. Pick other ports in Settings, or stop that program and press Retry.",
                GatewayFailure::Other(_) => "Fix it in Settings (ports, upstream), then press Retry.",
            };
            GatewaySays { tone: k.c.danger.icon, hollow: false, head: "Gateway not running".into(), under: Some(crate::ui::sentence(&why.to_string())), help: Some(help.to_owned()) }
        }
    }
}

pub(crate) fn resume_gateway(s: &mut State) {
    s.net(
        |b| Ok(b.start_gateway()),
        |s, _, started| {
            s.refresh_gateway_info();
            if matches!(started, Ok(Ok(()))) && s.screen == Screen::Connections {
                screens::connections::refresh(s);
            }
        },
    );
}

fn on_key(s: &mut State, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if rune_kit::shell::is_sidebar_toggle(ev) {
        s.sidebar.toggle();
        return true;
    }
    commands::late(s, ev, tx)
}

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

fn on_reopen(s: &mut State, _visible: bool, _tx: &mut Tx) -> bool {
    if let Some(app) = s.bridge.as_ref().and_then(|b| b.app.as_ref()) {
        app.set_dock_icon(true);
    }
    false
}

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

/// A terminal's Ctrl-C, `SIGTERM` and `SIGHUP` quit the app as its menu does, so the engine shuts down and its
/// chat turns' clients end with it. Their default ends the process alone, and a client runs on in its own group.
#[cfg(unix)]
fn quit_on_signals(app: rune::AppHandle<State>) {
    let listen = move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_io().build() else { return };
        runtime.block_on(async { mirage_cli::Stop::listen().asked().await });
        app.quit();
    };
    let _ = std::thread::Builder::new().name("mirage-signals".into()).spawn(listen);
}

/// The kit's own sidebar toggle draws the app's icon for it.
fn swap(icon: &rune::Icon) -> Option<&'static rune::Icon> {
    std::ptr::eq(icon, &rune_kit::shell::SIDEBAR).then_some(&crate::ui::icons::SIDEBAR)
}

/// `backend` is None offline, for scenes and screenshots.
pub fn build(backend: Option<Backend>) -> rune::App<State> {
    let spec =
        AppSpec { scenes: SCENES, on_key: Some(on_key), min_size: Some((900.0, 560.0)), fonts: theme::FONTS, families: theme::FAMILIES, ..AppSpec::without_init("Mirage", (1280.0, 800.0), view) };
    rune::text::set_icon_swap(Some(swap));
    // A bundled app gets its icon from the bundle; this gives `cargo run` the same one.
    let _ = rune::set_app_icon(include_bytes!("../assets/icon.png").as_slice());
    let app = rune::App::new(spec).on_key_capture(commands::capture);
    let Some(backend) = backend else {
        return app.init(|| State::new(None)).chrome(chrome());
    };
    let app = app.color_scheme(backend.settings().general.appearance.scheme());
    let handle = app.handle();
    #[cfg(unix)]
    quit_on_signals(handle.clone());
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
                        tx.animated();
                    }
                    changed || just_started
                });
            }
        });
        // Work a settings change put off lands when the last running chat turn ends; Settings and the
        // gateway's line follow then, not at the next tick.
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
