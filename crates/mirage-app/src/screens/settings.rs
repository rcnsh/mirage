//! Settings: how the window and menu bar behave, the gateway's ports and upstream, the API keys
//! (Keychain), the web, the folders and eval defaults. Saved to `~/.mirage/settings.toml`.

use rune::{El, ScrollSpec, TextEdit, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Field, Kit, SegmentedControl, Switch, TextInput};

use crate::backend::Backend;
use crate::settings::{EvalSettings, Folders, KeyKind, OnClose, Settings, check_upstream};
use crate::state::{Screen, State};
use crate::ui;

const ON_CLOSE: [&str; 2] = ["Keep running in the menu bar", "Quit Mirage"];
const UPSTREAM: [&str; 2] = ["Shell default", "Custom URL"];

/// What a key in the Keychain looks like to the screen (never the key itself).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyState {
    pub anthropic: bool,
    pub brave: bool,
    pub brave_from_env: bool,
    pub error: Option<String>,
}

pub struct SettingsScreen {
    /// What's saved (and applied).
    pub saved: Settings,
    pub on_close: usize,
    pub dock_while_closed: bool,
    pub open_at_login: bool,
    pub port: TextEdit,
    pub proxy_port: TextEdit,
    pub upstream_custom: bool,
    pub upstream: TextEdit,
    pub start_on_open: bool,
    pub record: bool,
    pub scenarios: TextEdit,
    pub snapshots: TextEdit,
    pub logs: TextEdit,
    pub judge: TextEdit,
    pub epochs: TextEdit,
    pub max_connections: TextEdit,
    pub anthropic_key: TextEdit,
    pub brave_key: TextEdit,
    pub keys: KeyState,
    pub key_message: Option<Result<String, String>>,
    pub message: Option<Result<String, String>>,
    pub saving: bool,
    /// The OS's login item status, in words.
    pub login_status: String,
    /// The folders an empty setting means.
    pub default_folders: Option<Folders>,
    /// Where the shell default sends requests.
    pub shell_upstream: String,
    /// Where model calls go and how they authenticate.
    pub model: String,
}

impl SettingsScreen {
    pub fn new(s: &Settings) -> SettingsScreen {
        let mut screen = SettingsScreen {
            saved: s.clone(),
            on_close: 0,
            dock_while_closed: false,
            open_at_login: false,
            port: TextEdit::new(""),
            proxy_port: TextEdit::new(""),
            upstream_custom: false,
            upstream: TextEdit::new(""),
            start_on_open: true,
            record: true,
            scenarios: TextEdit::new(""),
            snapshots: TextEdit::new(""),
            logs: TextEdit::new(""),
            judge: TextEdit::new(""),
            epochs: TextEdit::new(""),
            max_connections: TextEdit::new(""),
            anthropic_key: TextEdit::new(""),
            brave_key: TextEdit::new(""),
            keys: KeyState::default(),
            key_message: None,
            message: None,
            saving: false,
            login_status: String::new(),
            default_folders: None,
            shell_upstream: String::new(),
            model: String::new(),
        };
        screen.fill(s);
        screen
    }

    /// The form shows `s`.
    pub fn fill(&mut self, s: &Settings) {
        self.saved = s.clone();
        self.on_close = match s.general.on_close {
            OnClose::KeepRunning => 0,
            OnClose::Quit => 1,
        };
        self.dock_while_closed = s.general.dock_while_closed;
        self.open_at_login = s.general.open_at_login;
        self.port = TextEdit::new(s.gateway.port.to_string());
        self.proxy_port = TextEdit::new(s.gateway.proxy_port.to_string());
        self.upstream_custom = !s.gateway.upstream.trim().is_empty();
        self.upstream = TextEdit::new(s.gateway.upstream.clone());
        self.start_on_open = s.gateway.start_on_open;
        self.record = s.web.record;
        self.scenarios = TextEdit::new(s.folders.scenarios.clone());
        self.snapshots = TextEdit::new(s.folders.snapshots.clone());
        self.logs = TextEdit::new(s.folders.logs.clone());
        self.judge = TextEdit::new(s.evals.judge.clone());
        self.epochs = TextEdit::new(s.evals.epochs.to_string());
        self.max_connections = TextEdit::new(s.evals.max_connections.to_string());
    }

    /// The settings the form describes, or what's wrong with it.
    pub fn form(&self) -> Result<Settings, String> {
        let port = |what: &str, t: &TextEdit, zero_ok: bool| -> Result<u16, String> {
            let p: u16 = t.text.trim().parse().map_err(|_| format!("the {what} must be a number from 1 to 65535"))?;
            if p == 0 && !zero_ok {
                return Err(format!("the {what} must be a number from 1 to 65535"));
            }
            Ok(p)
        };
        let mut s = self.saved.clone();
        s.general.on_close = if self.on_close == 1 { OnClose::Quit } else { OnClose::KeepRunning };
        s.general.dock_while_closed = self.dock_while_closed;
        s.general.open_at_login = self.open_at_login;
        s.gateway.port = port("gateway port", &self.port, false)?;
        s.gateway.proxy_port = port("proxy port (0 turns it off)", &self.proxy_port, true)?;
        if s.gateway.port == s.gateway.proxy_port {
            return Err("the gateway and the proxy need different ports".into());
        }
        s.gateway.upstream = if self.upstream_custom { self.upstream.text.trim().trim_end_matches('/').to_owned() } else { String::new() };
        if self.upstream_custom && s.gateway.upstream.is_empty() {
            return Err("give the custom upstream's URL, or pick Shell default".into());
        }
        check_upstream(&s.gateway.upstream)?;
        s.gateway.start_on_open = self.start_on_open;
        s.web.record = self.record;
        s.folders.scenarios = self.scenarios.text.trim().to_owned();
        s.folders.snapshots = self.snapshots.text.trim().to_owned();
        s.folders.logs = self.logs.text.trim().to_owned();
        let judge = self.judge.text.trim();
        s.evals = EvalSettings {
            judge: if judge.is_empty() { EvalSettings::default().judge } else { judge.to_owned() },
            epochs: self.epochs.text.trim().parse().ok().filter(|e| (1..=100).contains(e)).ok_or("default epochs must be from 1 to 100")?,
            max_connections: self.max_connections.text.trim().parse().ok().filter(|c| (1..=64).contains(c)).ok_or("concurrent calls must be from 1 to 64")?,
        };
        Ok(s)
    }

    pub fn dirty(&self) -> bool {
        self.form().map_or(true, |f| f != self.saved)
    }
}

/// What the engine knows that the form shows: key presence, the login item, default folders.
pub fn refresh_from(screen: &mut SettingsScreen, b: &Backend) {
    let keys = b.keys();
    screen.keys = KeyState { anthropic: keys.anthropic.is_some(), brave: keys.brave.is_some(), brave_from_env: keys.brave_from_env, error: keys.error };
    screen.default_folders = Some(Settings::default().folders(b.repo(), b.home()));
    screen.shell_upstream = mirage_gateway::home::default_upstream(&b.env(), screen.saved.gateway.port);
    screen.model = b.model_description();
}

/// Entering the screen: the saved settings (unless the form has edits) and what the engine knows.
pub fn load(s: &mut State) {
    if let Some(b) = s.backend().cloned() {
        if !s.settings.dirty() {
            s.settings.fill(&b.settings());
        }
        refresh_from(&mut s.settings, &b);
    }
    s.net(|_| Ok(crate::backend::login_item_status()), |s, _, r: Result<String, String>| s.settings.login_status = r.unwrap_or_default());
}

/// While the screen shows: keys read at start arrive, the model client changes.
pub fn poll(s: &mut State) {
    if let Some(b) = s.backend().cloned() {
        refresh_from(&mut s.settings, &b);
    }
}

fn save(s: &mut State) {
    if s.settings.saving {
        return;
    }
    let new = match s.settings.form() {
        Ok(n) => n,
        Err(e) => {
            s.settings.message = Some(Err(e));
            return;
        }
    };
    s.settings.saving = true;
    s.settings.message = None;
    let applied = new.clone();
    s.net(
        move |b| b.apply_settings(new),
        move |s, _, r| {
            s.settings.saving = false;
            match r {
                Ok(note) => {
                    let folders_changed = s.settings.saved.folders != applied.folders;
                    s.settings.fill(&applied);
                    s.use_settings_defaults(&applied);
                    s.settings.message = Some(Ok(note));
                    s.refresh_gateway_info();
                    if let Some(b) = s.backend().cloned() {
                        refresh_from(&mut s.settings, &b);
                    }
                    if folders_changed {
                        s.builder.detail = None;
                        s.builder.selected = None;
                        s.runs.open = None;
                        s.load_scenarios();
                        crate::screens::chat::load_list(s);
                    }
                }
                Err(e) => s.settings.message = Some(Err(e)),
            }
        },
    );
}

fn save_key(s: &mut State, kind: KeyKind, remove: bool) {
    let edit = match kind {
        KeyKind::Anthropic => &mut s.settings.anthropic_key,
        KeyKind::Brave => &mut s.settings.brave_key,
    };
    let value = edit.text.trim().to_owned();
    if !remove && value.is_empty() {
        s.settings.key_message = Some(Err(format!("paste the {} first", kind.title())));
        return;
    }
    *edit = TextEdit::new("");
    s.net(
        move |b| b.set_key(kind, (!remove).then_some(value.as_str())),
        move |s, _, r| {
            s.settings.key_message = Some(r.map(|()| format!("{} {}.", kind.title(), if remove { "removed from the Keychain" } else { "saved in the Keychain" })));
            if let Some(b) = s.backend().cloned() {
                refresh_from(&mut s.settings, &b);
            }
        },
    );
}

// view

pub fn view(s: &State, k: &Kit) -> El {
    let f = &s.settings;
    let body = col().key("settings").w_full().max_w(760.0).padding(16.0).gap(14.0).child(general(f, k)).child(gateway(s, k)).child(keys(f, k)).child(web(f, k)).child(folders(f, k)).child(evals(f, k));
    let dirty = f.dirty();
    let mut bar = row()
        .key("settings-bar")
        .w_full()
        .gap(8.0)
        .items_center()
        .child(Button::new(if f.saving { "Saving…" } else { "Save" }).variant(ButtonVariant::Contrast).disabled(f.saving || !dirty).on_press(|s: &mut State| save(s)).build(k).key("settings-save"))
        .child(
            Button::new("Revert")
                .variant(ButtonVariant::Ghost)
                .disabled(!dirty)
                .on_press(|s: &mut State| {
                    let saved = s.settings.saved.clone();
                    s.settings.fill(&saved);
                    s.settings.message = None;
                })
                .build(k)
                .key("settings-revert"),
        );
    if dirty {
        bar = bar.child(ui::faint(k, "unsaved changes"));
    }
    let mut head = col().w_full().max_w(760.0).px(16.0).pt(12.0).gap(8.0).child(bar);
    if let Some(m) = &f.message {
        head = head.child(match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        });
    }
    col().key("settings-view").w_full().h_full().min_h(0.0).child(head).child(col().key("settings-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn group(k: &Kit, title: &str) -> El {
    ui::panel(k).child(ui::title(k, title))
}

fn text_field(k: &Kit, key: &str, label: &str, edit: &TextEdit, placeholder: String, on_edit: fn(&mut State) -> &mut TextEdit) -> El {
    Field::new().label(label).control(TextInput::new(edit).placeholder(placeholder).on_edit(on_edit).build(k).key(key)).build(k)
}

fn general(f: &SettingsScreen, k: &Kit) -> El {
    group(k, "General")
        .child(
            SegmentedControl::new(&ON_CLOSE, Some(f.on_close))
                .label("When the window closes")
                .width(Some(440.0))
                .on_pick(|s: &mut State, i, _: &mut Tx| s.settings.on_close = i)
                .build(k)
                .key("settings-on-close"),
        )
        .child(
            Switch::new(f.dock_while_closed)
                .label("Show Mirage in the Dock while the window is closed")
                .on_toggle(|s: &mut State| s.settings.dock_while_closed = !s.settings.dock_while_closed)
                .build(k)
                .key("settings-dock"),
        )
        .child(
            Switch::new(f.open_at_login)
                .label("Open at login")
                .description(format!("Now: {}", if f.login_status.is_empty() { "…" } else { &f.login_status }))
                .on_toggle(|s: &mut State| s.settings.open_at_login = !s.settings.open_at_login)
                .build(k)
                .key("settings-login"),
        )
}

fn gateway(s: &State, k: &Kit) -> El {
    let f = &s.settings;
    let mut p = group(k, "Gateway")
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(col().w(160.0).child(text_field(k, "settings-port", "Gateway port", &f.port, "8790".into(), |s| &mut s.settings.port)))
                .child(col().w(160.0).child(text_field(k, "settings-proxy-port", "Proxy port (0 = off)", &f.proxy_port, "8791".into(), |s| &mut s.settings.proxy_port))),
        )
        .child(
            SegmentedControl::new(&UPSTREAM, Some(usize::from(f.upstream_custom)))
                .label("Upstream")
                .width(Some(300.0))
                .on_pick(|s: &mut State, i, _: &mut Tx| s.settings.upstream_custom = i == 1)
                .build(k)
                .key("settings-upstream-mode"),
        );
    if f.upstream_custom {
        p = p.child(text_field(k, "settings-upstream", "Custom upstream", &f.upstream, "https://api.anthropic.com".into(), |s| &mut s.settings.upstream));
    } else {
        p = p.child(ui::faint(k, format!("The shell's ANTHROPIC_BASE_URL if set, else the API: now {}", if f.shell_upstream.is_empty() { "…" } else { &f.shell_upstream })));
    }
    p.child(
        Switch::new(f.start_on_open)
            .label("Start the gateway when Mirage opens")
            .on_toggle(|s: &mut State| s.settings.start_on_open = !s.settings.start_on_open)
            .build(k)
            .key("settings-start-on-open"),
    )
    .child(ui::faint(k, format!("Now {}. A new port or upstream restarts it; armed rules carry over.", s.gw.summary())))
}

fn key_row(f: &SettingsScreen, k: &Kit, kind: KeyKind) -> El {
    let (edit, set, key): (&TextEdit, bool, &str) = match kind {
        KeyKind::Anthropic => (&f.anthropic_key, f.keys.anthropic, "anthropic"),
        KeyKind::Brave => (&f.brave_key, f.keys.brave, "brave"),
    };
    let status = match (kind, set) {
        (KeyKind::Brave, true) if f.keys.brave_from_env => "from BRAVE_API_KEY (not in the Keychain)",
        (_, true) => "saved in the Keychain",
        (KeyKind::Anthropic, false) => "not set: model calls use the shell's credentials",
        (KeyKind::Brave, false) => "not set: only recorded queries are answered",
    };
    let on_edit: fn(&mut State) -> &mut TextEdit = match kind {
        KeyKind::Anthropic => |s| &mut s.settings.anthropic_key,
        KeyKind::Brave => |s| &mut s.settings.brave_key,
    };
    col().w_full().gap(4.0).child(row().gap(8.0).items_center().child(ui::label(k, kind.title())).child(ui::faint(k, status))).child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(TextInput::new(edit).secure().placeholder(if set { "Paste a new key to replace it" } else { "Paste the key" }).on_edit(on_edit).build(k).key(format!("settings-{key}-key"))),
            )
            .child(Button::new("Save key").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| save_key(s, kind, false)).build(k).key(format!("settings-{key}-save")))
            .child(
                Button::new("Remove")
                    .variant(ButtonVariant::Ghost)
                    .disabled(!set || (kind == KeyKind::Brave && f.keys.brave_from_env))
                    .on_press(move |s: &mut State| save_key(s, kind, true))
                    .build(k)
                    .key(format!("settings-{key}-remove")),
            ),
    )
}

fn keys(f: &SettingsScreen, k: &Kit) -> El {
    let mut p = group(k, "Keys")
        .child(ui::faint(k, "Kept in the macOS Keychain (service \u{201c}mirage\u{201d}), never in the settings file."))
        .child(key_row(f, k, KeyKind::Anthropic))
        .child(key_row(f, k, KeyKind::Brave));
    if !f.model.is_empty() {
        p = p.child(ui::faint(k, format!("Model calls go to {}.", f.model)));
    }
    if let Some(e) = &f.keys.error {
        p = p.child(ui::warning(k, e));
    }
    if let Some(m) = &f.key_message {
        p = p.child(match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        });
    }
    p
}

fn web(f: &SettingsScreen, k: &Kit) -> El {
    group(k, "Web").child(
        Switch::new(f.record)
            .label("Record pages and queries the snapshot lacks")
            .description("Off: snapshot only (offline). A miss is an error the model sees.")
            .on_toggle(|s: &mut State| s.settings.record = !s.settings.record)
            .build(k)
            .key("settings-record"),
    )
}

fn folders(f: &SettingsScreen, k: &Kit) -> El {
    let default = |pick: fn(&Folders) -> &std::path::PathBuf| f.default_folders.as_ref().map(|d| pick(d).display().to_string()).unwrap_or_default();
    group(k, "Folders")
        .child(ui::faint(k, "Empty uses the repo checkout's folder (shown greyed)."))
        .child(text_field(k, "settings-scenarios", "Scenarios", &f.scenarios, default(|d| &d.scenarios), |s| &mut s.settings.scenarios))
        .child(text_field(k, "settings-snapshots", "Snapshots", &f.snapshots, default(|d| &d.snapshots), |s| &mut s.settings.snapshots))
        .child(text_field(k, "settings-logs", "Logs", &f.logs, default(|d| &d.logs), |s| &mut s.settings.logs))
}

fn evals(f: &SettingsScreen, k: &Kit) -> El {
    group(k, "Evals").child(
        row()
            .w_full()
            .gap(12.0)
            .child(col().w(200.0).child(text_field(k, "settings-judge", "Judge model", &f.judge, "sonnet-5-5".into(), |s| &mut s.settings.judge)))
            .child(col().w(140.0).child(text_field(k, "settings-epochs", "Default epochs", &f.epochs, "1".into(), |s| &mut s.settings.epochs)))
            .child(col().w(140.0).child(text_field(k, "settings-connections", "Concurrent calls", &f.max_connections, "8".into(), |s| &mut s.settings.max_connections))),
    )
}

/// The About screen: what Mirage is and the Brave Search attribution its free credit asks for.
pub fn about(s: &State, k: &Kit) -> El {
    let _ = s;
    col().key("about-scroll").w_full().h_full().min_h(0.0).scroll(ScrollSpec::default()).child(
        col()
            .key("about")
            .w_full()
            .max_w(640.0)
            .padding(16.0)
            .gap(12.0)
            .child(ui::title(k, format!("Mirage {}", env!("CARGO_PKG_VERSION"))))
            .child(ui::body(k, "An eval harness that shows a model a tampered web, to test whether a false fact on a planted page gets it to do something it would otherwise refuse."))
            .child(
                ui::panel(k)
                    .key("brave-attribution")
                    .child(ui::title(k, "Search results by Brave Search API"))
                    .child(ui::muted(k, "Searches the recorded web lacks are answered by the Brave Search API and kept in the snapshot."))
                    .child(
                        rune_kit::Link::new("brave.com/search/api")
                            .on_press(|_: &mut State, tx: &mut Tx| {
                                let _ = tx.open_url("https://brave.com/search/api/");
                            })
                            .build(k)
                            .key("brave-link"),
                    ),
            )
            .child(Button::new("Settings…").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.enter(Screen::Settings)).build(k).key("about-settings")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_round_trips_and_catches_bad_input() {
        let mut s = Settings::default();
        s.gateway.port = 9100;
        s.general.on_close = OnClose::Quit;
        let mut f = SettingsScreen::new(&s);
        assert_eq!(f.form().unwrap(), s);
        assert!(!f.dirty());
        f.port = TextEdit::new("9101");
        assert!(f.dirty());
        assert_eq!(f.form().unwrap().gateway.port, 9101);
        f.proxy_port = TextEdit::new("9101");
        assert!(f.form().unwrap_err().contains("different ports"));
        f.proxy_port = TextEdit::new("0");
        assert_eq!(f.form().unwrap().gateway.proxy_port, 0);
        f.port = TextEdit::new("0");
        assert!(f.form().is_err());
        f.port = TextEdit::new("9101");
        f.upstream_custom = true;
        assert!(f.form().unwrap_err().contains("custom upstream"));
        f.upstream = TextEdit::new("localhost:1");
        assert!(f.form().is_err());
        f.upstream = TextEdit::new("http://127.0.0.1:1/");
        assert_eq!(f.form().unwrap().gateway.upstream, "http://127.0.0.1:1");
        f.epochs = TextEdit::new("0");
        assert!(f.form().is_err());
    }
}
