//! The menu bar item (the notification area's icon on Windows, a StatusNotifierItem on Linux): the
//! gateway's status, Open Mirage, copy the `mirage claude` command, pause or resume the gateway,
//! Settings…, Quit Mirage. Its icon (the logo's Horizon mark: a template image macOS tints, and
//! elsewhere the brand's steel, which reads on a light or a dark taskbar) dims while the gateway is
//! paused or failed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{AppHandle, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::backend::Backend;
use crate::backend::gateway::{GatewayInfo, Phase};
use crate::state::{Screen, State};

/// Where the item lives, as messages name it.
pub const TRAY: &str = if cfg!(target_os = "macos") { "the menu bar" } else { "the system tray" };

/// The menu bar item; dropping it removes the icon.
pub struct MenuBar {
    tray: Arc<Mutex<Option<Tray>>>,
}

impl Drop for MenuBar {
    fn drop(&mut self) {
        drop(self.tray.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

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
        TrayItem::action("copy-env", "Copy `mirage claude` command").enabled(info.running()),
        TrayItem::action("copy-codex", "Copy `mirage codex` command").enabled(info.running()),
        toggle,
        TrayItem::Separator,
        TrayItem::action("settings", "Settings…"),
        TrayItem::action("quit", "Quit Mirage"),
    ]
}

pub fn open_window(app: &AppHandle<State>) {
    app.set_dock_icon(true);
    app.open();
}

/// Puts `text` on the clipboard (works with no window open).
pub(crate) fn copy(text: &str) {
    if let Err(e) = rune::clipboard::clipboard_write_formats(rune::ClipboardOffer::new().text(text)) {
        eprintln!("mirage: couldn't copy: {e}");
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
                "copy-codex" => copy(&events_backend.codex_command()),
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
                eprintln!("mirage: no item in {TRAY}: {e}");
                return None;
            }
        }
        let watched = Arc::downgrade(&slot);
        // Without it the item stays as it was drawn: it works, but doesn't follow the gateway.
        let watcher = std::thread::Builder::new().name("mirage-menubar".into()).spawn(move || {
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
        if let Err(e) = watcher {
            eprintln!("mirage: the {TRAY} item won't follow the gateway (no thread to watch it): {e}");
        }
        Some(MenuBar { tray: slot })
    }
}

/// The logo's Horizon mark (a peak over the water and its reflection in two strips, the lower one
/// drifted), 44×44 (22 pt at 2×), as a template image on macOS; dimmed when the gateway isn't running.
pub fn icon(running: bool) -> TrayIcon {
    let mut px = glyph(if running { 1.0 } else { 0.35 });
    if !cfg!(target_os = "macos") {
        // Steel: no OS tints it, and black would vanish on a dark taskbar.
        let [_, r, g, b] = crate::theme::STEEL.to_be_bytes();
        for p in px.chunks_mut(4) {
            p[..3].copy_from_slice(&[r, g, b]);
        }
    }
    TrayIcon::rgba(SIZE, SIZE, px).template(cfg!(target_os = "macos"))
}

const SIZE: u32 = 44;

/// The mark's shapes in its own 32-unit square (`docs/mark.svg`), each with its opacity.
const SHAPES: [(&[(f32, f32)], f32); 3] =
    [(&[(16.0, 4.5), (26.5, 15.0), (5.5, 15.0)], 1.0), (&[(6.6, 17.6), (25.4, 17.6), (21.4, 21.6), (10.6, 21.6)], 1.0), (&[(14.3, 23.6), (22.3, 23.6), (18.3, 27.6)], 0.7)];

/// Whether `(x, y)` is inside a convex polygon given clockwise in screen coordinates.
fn inside(poly: &[(f32, f32)], x: f32, y: f32) -> bool {
    (0..poly.len()).all(|k| {
        let (a, b) = (poly[k], poly[(k + 1) % poly.len()]);
        (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0) >= 0.0
    })
}

/// The glyph's pixels (black, with coverage as alpha, times `opacity`), drawn from the mark's
/// own geometry with 4×4 supersampling.
pub fn glyph(opacity: f32) -> Vec<u8> {
    const SCALE: f32 = 1.55;
    const N: u32 = 4;
    let mut px = vec![0u8; (SIZE * SIZE * 4) as usize];
    for j in 0..SIZE {
        for i in 0..SIZE {
            let mut cover = 0.0;
            for sj in 0..N {
                for si in 0..N {
                    let x = (i as f32 + (si as f32 + 0.5) / N as f32 - SIZE as f32 / 2.0) / SCALE + 16.0;
                    let y = (j as f32 + (sj as f32 + 0.5) / N as f32 - SIZE as f32 / 2.0) / SCALE + 16.0;
                    cover += SHAPES.iter().filter(|(p, _)| inside(p, x, y)).map(|(_, o)| *o).fold(0.0, f32::max);
                }
            }
            let at = ((j * SIZE + i) * 4) as usize;
            px[at + 3] = (cover / (N * N) as f32 * opacity * 255.0).round() as u8;
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_follows_the_gateway() {
        let mut info = GatewayInfo { phase: Phase::Running, armed: 2, ..GatewayInfo::starting(8790, Some(8791)) };
        let ids = |items: &[TrayItem]| items.iter().filter_map(|i| if let TrayItem::Action { id, .. } = i { Some(id.clone()) } else { None }).collect::<Vec<_>>();
        let m = menu(&info);
        assert_eq!(ids(&m), ["status", "open", "copy-env", "copy-codex", "pause", "settings", "quit"]);
        assert!(matches!(&m[0], TrayItem::Action { label, enabled: false, .. } if label == "Gateway on :8790, proxy on :8791 · 2 rules armed"));
        info.phase = Phase::Failed(crate::backend::gateway::GatewayFailure::PortInUse(8790));
        let m = menu(&info);
        assert!(ids(&m).contains(&"resume".to_owned()));
        assert!(matches!(&m[0], TrayItem::Action { label, .. } if label == "Gateway stopped: port 8790 is in use"));
        for item in [&m[3], &m[4]] {
            assert!(matches!(item, TrayItem::Action { enabled: false, .. }), "no client command without a gateway");
        }
    }

    #[test]
    fn the_dimmed_icon_is_fainter() {
        let alpha = |px: Vec<u8>| px.chunks(4).map(|p| u32::from(p[3])).sum::<u32>();
        let (on, off) = (alpha(glyph(1.0)), alpha(glyph(0.35)));
        assert!(on > 0 && off < on / 2, "{on} vs {off}");
    }
}
