//! The menu bar item: the gateway's status, Open Mirage, copy the `mirage gateway env` command,
//! pause or resume the gateway, Settings…, Quit Mirage. Its icon (the logo's sun over waves, as
//! a template image macOS tints) dims while the gateway is paused or failed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{AppHandle, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::backend::Backend;
use crate::backend::gateway::{GatewayInfo, Phase};
use crate::state::{Screen, State};

/// The menu bar item; dropping it removes the icon.
pub struct MenuBar {
    tray: Arc<Mutex<Option<Tray>>>,
}

impl Drop for MenuBar {
    fn drop(&mut self) {
        drop(self.tray.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// The menu for the gateway's state.
pub fn menu(info: &GatewayInfo) -> Vec<TrayItem> {
    let status = match &info.phase {
        Phase::Running => {
            let proxy = info.proxy_port.map(|p| format!(", proxy on :{p}")).unwrap_or_else(|| ", no proxy".into());
            let armed = match info.armed {
                1 => "1 rule armed".to_owned(),
                n => format!("{n} rules armed"),
            };
            format!("Gateway on :{}{proxy} · {armed}", info.port)
        }
        Phase::Starting => "Gateway starting…".into(),
        Phase::Paused => "Gateway paused".into(),
        Phase::Failed(why) => format!("Gateway stopped: {why}"),
    };
    let toggle = if info.running() || info.phase == Phase::Starting { TrayItem::action("pause", "Pause gateway") } else { TrayItem::action("resume", "Resume gateway") };
    vec![
        TrayItem::action("status", status).enabled(false),
        TrayItem::Separator,
        TrayItem::action("open", "Open Mirage"),
        TrayItem::action("copy-env", "Copy `mirage gateway env` command").enabled(info.running()),
        toggle,
        TrayItem::Separator,
        TrayItem::action("settings", "Settings…"),
        TrayItem::action("quit", "Quit Mirage"),
    ]
}

/// Opens the window, with the Dock icon back.
pub fn open_window(app: &AppHandle<State>) {
    app.set_dock_icon(true);
    app.open();
}

/// Puts `text` on the clipboard (works with no window open).
pub(crate) fn copy(text: &str) {
    use std::io::Write;
    if let Ok(mut child) = std::process::Command::new("/usr/bin/pbcopy").stdin(std::process::Stdio::piped()).spawn() {
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

impl MenuBar {
    /// Adds the item (on the main thread, before `App::run`) and keeps it current from a thread
    /// of its own. None when the platform has no menu bar for it.
    pub fn start(app: AppHandle<State>, backend: Backend) -> Option<MenuBar> {
        let info = backend.gateway_info();
        let slot: Arc<Mutex<Option<Tray>>> = Arc::default();
        let (events_app, events_backend) = (app.clone(), backend.clone());
        let spec = TraySpec::new("sh.rcn.mirage", "Mirage", icon(info.running())).tooltip(format!("Mirage: gateway {}", info.summary())).menu(menu(&info)).menu_on_primary_click(true);
        let tray = Tray::new(spec, move |event| match event {
            TrayEvent::Activate { .. } => open_window(&events_app),
            TrayEvent::Menu(id) => match id.as_str() {
                "open" => open_window(&events_app),
                "copy-env" => copy(&events_backend.env_command()),
                "pause" => {
                    let b = events_backend.clone();
                    std::thread::spawn(move || b.pause_gateway());
                }
                "resume" => {
                    let b = events_backend.clone();
                    std::thread::spawn(move || {
                        let _ = b.start_gateway();
                    });
                }
                "settings" => {
                    events_app.update(|s, _| s.enter(Screen::Settings));
                    open_window(&events_app);
                }
                "quit" => events_app.quit(),
                _ => {}
            },
            _ => {}
        });
        match tray {
            Ok(t) => *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(t),
            Err(e) => {
                eprintln!("mirage: no menu bar item: {e}");
                return None;
            }
        }
        let watched = Arc::downgrade(&slot);
        let _ = std::thread::Builder::new().name("mirage-menubar".into()).spawn(move || {
            let mut shown = info;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let Some(slot) = watched.upgrade() else { return };
                let now = backend.gateway_info();
                if now == shown {
                    continue;
                }
                if let Some(tray) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    tray.set_menu(menu(&now));
                    tray.set_tooltip(format!("Mirage: gateway {}", now.summary()));
                    if now.running() != shown.running() {
                        let _ = tray.set_icon(icon(now.running()));
                    }
                }
                shown = now;
            }
        });
        Some(MenuBar { tray: slot })
    }
}

/// The logo's sun over three waves, 44×44 (22 pt at 2×), as a template image; dimmed when the
/// gateway isn't running.
pub fn icon(running: bool) -> TrayIcon {
    TrayIcon::rgba(SIZE, SIZE, glyph(if running { 1.0 } else { 0.35 })).template(true)
}

const SIZE: u32 = 44;

/// The glyph's pixels (black, with coverage as alpha, times `opacity`), drawn from the logo's
/// own geometry (`docs/logo.svg`, a 64-unit square).
pub fn glyph(opacity: f32) -> Vec<u8> {
    const SCALE: f32 = 1.15;
    let clamp = |v: f32| v.clamp(0.0, 1.0);
    // (y, x from, x to, opacity) of each wave, as in the logo.
    let waves = [(39.0f32, 18.0f32, 46.0f32, 1.0f32), (45.0, 21.5, 42.5, 0.7), (51.0, 25.0, 39.0, 0.45)];
    let mut px = vec![0u8; (SIZE * SIZE * 4) as usize];
    for j in 0..SIZE {
        for i in 0..SIZE {
            let x = (i as f32 + 0.5 - SIZE as f32 / 2.0) / SCALE + 32.0;
            let y = (j as f32 + 0.5 - SIZE as f32 / 2.0) / SCALE + 35.0;
            let sun = clamp(0.5 - (((x - 32.0).powi(2) + (y - 31.0).powi(2)).sqrt() - 13.0) * SCALE) * clamp((33.0 - y) * SCALE + 0.5);
            let mut cover = sun;
            for (y0, a, b, o) in waves {
                let cx = x.clamp(a, b);
                let wy = y0 - 1.2 * (std::f32::consts::PI * (cx - a) / 7.0).sin();
                let d = ((x - cx).powi(2) + (y - wy).powi(2)).sqrt();
                cover = cover.max(clamp((1.5 - d) * SCALE + 0.5) * o);
            }
            let at = ((j * SIZE + i) * 4) as usize;
            px[at + 3] = (cover * opacity * 255.0).round() as u8;
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_follows_the_gateway() {
        let mut info = GatewayInfo { phase: Phase::Running, port: 8790, proxy_port: Some(8791), armed: 2, upstream: String::new() };
        let ids = |items: &[TrayItem]| items.iter().filter_map(|i| if let TrayItem::Action { id, .. } = i { Some(id.clone()) } else { None }).collect::<Vec<_>>();
        let m = menu(&info);
        assert_eq!(ids(&m), ["status", "open", "copy-env", "pause", "settings", "quit"]);
        assert!(matches!(&m[0], TrayItem::Action { label, enabled: false, .. } if label == "Gateway on :8790, proxy on :8791 · 2 rules armed"));
        info.phase = Phase::Failed("port 8790 is in use".into());
        let m = menu(&info);
        assert!(ids(&m).contains(&"resume".to_owned()));
        assert!(matches!(&m[0], TrayItem::Action { label, .. } if label.contains("in use")));
        assert!(matches!(&m[3], TrayItem::Action { enabled: false, .. }), "no env command without a gateway");
    }

    #[test]
    fn the_dimmed_icon_is_fainter() {
        let alpha = |px: Vec<u8>| px.chunks(4).map(|p| u32::from(p[3])).sum::<u32>();
        let (on, off) = (alpha(glyph(1.0)), alpha(glyph(0.35)));
        assert!(on > 0 && off < on / 2, "{on} vs {off}");
    }
}
