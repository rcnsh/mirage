//! Settings, in five tabs, saved to `~/.mirage/settings.toml`. Keys go to `~/.mirage/keys.toml`;
//! a client's sign-in stays the client's.

use rune::{El, ScrollSpec, Span, TextEdit, Tx, col, row, text};
use rune_kit::{Checkbox, Kit, Link, RadioGroup, RadioItem, RadioSurface, Switch, TextInput};

use crate::backend::change::Reaction;
use crate::backend::{Backend, Client, SignIn};
use crate::cli_link::CliStatus;
use crate::clients;
use mirage_chat::choice::Choosing;
use mirage_core::SearchProvider;
use mirage_core::keys::Source;

use mirage_model::{Provider, Reasoning};

use crate::settings::{Appearance, Folders, KeyKind, Keys, MODEL_KEYS, OnClose, SEARCHES, SearchChoice, Settings, check_upstream, key_model, key_placeholder, search_choice};
use crate::state::State;
use crate::theme::{size, space};
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::engines;
use crate::ui::icons;
use crate::ui::judge_pick::{self, JudgePick};

impl Choice for OnClose {
    const ALL: &'static [OnClose] = &[OnClose::KeepRunning, OnClose::Quit];

    fn label(self) -> &'static str {
        match self {
            OnClose::KeepRunning => "Keep running",
            OnClose::Quit => "Quit",
        }
    }
}

impl Choice for Appearance {
    const ALL: &'static [Appearance] = &[Appearance::System, Appearance::Light, Appearance::Dark];

    fn label(self) -> &'static str {
        match self {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    General,
    Gateway,
    Web,
    Models,
    Accounts,
}

impl Choice for Tab {
    const ALL: &'static [Tab] = &[Tab::General, Tab::Gateway, Tab::Web, Tab::Models, Tab::Accounts];

    fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Gateway => "Gateway",
            Tab::Web => "Web",
            Tab::Models => "Models",
            Tab::Accounts => "Accounts",
        }
    }
}

impl Tab {
    pub fn slug(self) -> &'static str {
        match self {
            Tab::General => "general",
            Tab::Gateway => "gateway",
            Tab::Web => "web",
            Tab::Models => "models",
            Tab::Accounts => "accounts",
        }
    }
}

/// With no engine (a scene), the saved choice when its key is set, else keyless.
pub fn search_in_use(s: &State) -> &'static str {
    let p = match s.backend() {
        Some(b) => b.search().provider(),
        None => {
            let chosen = s.settings.saved.web.search;
            if KeyKind::for_search(chosen).is_none_or(|k| s.settings.keys.set(k)) { chosen } else { SearchProvider::Keyless }
        }
    };
    search_choice(p).name
}

/// A custom endpoint as Accounts shows it: names only, never a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointState {
    pub host: String,
    pub label: Option<String>,
    pub url: String,
    /// The first is the one runs use.
    pub apis: Vec<&'static str>,
    /// In name order.
    pub saved: Vec<String>,
    pub in_use: Option<String>,
    pub unclear: Option<String>,
}

impl EndpointState {
    pub fn of(endpoint: &mirage_core::keys::Endpoint) -> EndpointState {
        let (in_use, unclear) = match endpoint.in_use() {
            Ok(saved) => (saved.map(|s| s.name.clone()), None),
            Err(why) => (None, Some(why)),
        };
        EndpointState {
            host: endpoint.host.clone(),
            label: endpoint.label.clone(),
            url: endpoint.url(),
            apis: endpoint.apis.iter().map(|a| a.as_str()).collect(),
            saved: endpoint.keys().iter().map(|s| s.name.clone()).collect(),
            in_use,
            unclear,
        }
    }
}

/// Names only, never a key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyState {
    /// In name order.
    saved: [Vec<String>; KeyKind::ALL.len()],
    in_use: [Option<Source>; KeyKind::ALL.len()],
    unclear: [Option<String>; KeyKind::ALL.len()],
    /// In host order.
    pub endpoints: Vec<EndpointState>,
    pub error: Option<String>,
}

impl KeyState {
    pub fn of(keys: &Keys) -> KeyState {
        KeyState {
            saved: KeyKind::ALL.map(|kind| keys.file.of(kind).iter().map(|saved| saved.name.clone()).collect()),
            in_use: keys.sources(),
            unclear: KeyKind::ALL.map(|kind| keys.unclear(kind)),
            endpoints: keys.file.endpoints().iter().map(EndpointState::of).collect(),
            error: keys.error.as_ref().map(ToString::to_string),
        }
    }

    pub fn with_shell_key(mut self, kind: KeyKind) -> KeyState {
        self.in_use[kind.index()] = Some(Source::Environment);
        self
    }

    /// This state with `kind`'s keys saved under `names`, and `default` the one in use; with
    /// several and no default, none is (scenes and tests).
    pub fn with_saved(mut self, kind: KeyKind, names: &[&str], default: Option<&str>) -> KeyState {
        self.saved[kind.index()] = names.iter().map(|name| (*name).to_owned()).collect();
        self.in_use[kind.index()] = default.map(|name| Source::File(name.to_owned()));
        self.unclear[kind.index()] = (default.is_none() && names.len() > 1).then(|| format!("{} {}s are saved ({}) and none is the default", names.len(), kind.title(), names.join(", ")));
        self
    }

    pub fn set(&self, kind: KeyKind) -> bool {
        self.in_use[kind.index()].is_some()
    }

    /// From the shell's environment, not the keys file, so the screen can't remove it.
    pub fn from_env(&self, kind: KeyKind) -> bool {
        self.in_use[kind.index()] == Some(Source::Environment)
    }

    pub fn saved(&self, kind: KeyKind) -> &[String] {
        &self.saved[kind.index()]
    }

    /// `None` when the key in use is the shell's.
    pub fn in_use(&self, kind: KeyKind) -> Option<&str> {
        match &self.in_use[kind.index()] {
            Some(Source::File(name)) => Some(name),
            _ => None,
        }
    }

    /// Why `kind`'s saved keys have no default, when they don't.
    pub fn unclear(&self, kind: KeyKind) -> Option<&str> {
        self.unclear[kind.index()].as_deref()
    }
}

const COPIED_TICKS: u64 = 2;

/// Where a wrong value is said: under the fields it is about while their tab shows, else above
/// every tab.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Under {
    Ports,
    Forwarding,
    Evals,
}

pub struct SettingsScreen {
    pub tab: Tab,
    pub saved: Settings,
    /// Every switch as clicked, the text as last settled.
    pub want: Settings,
    /// The theme the window is drawn in: the view reads it here, so a pick shows at once.
    pub appearance: Appearance,
    pub on_close: OnClose,
    pub dock_while_closed: bool,
    pub open_at_login: bool,
    pub port: TextEdit,
    pub proxy_port: TextEdit,
    pub upstream_custom: bool,
    pub upstream: TextEdit,
    /// Off: the default ([`SettingsScreen::shell_openai_upstream`] for an API key's, else OpenAI's).
    pub openai_upstream_custom: bool,
    pub openai_upstream: TextEdit,
    pub start_on_open: bool,
    pub record: bool,
    pub search: SearchProvider,
    pub environments: TextEdit,
    pub snapshots: TextEdit,
    pub logs: TextEdit,
    pub judge: JudgePick,
    pub judge_reasoning: bool,
    pub judge_level: Reasoning,
    pub epochs: TextEdit,
    pub max_connections: TextEdit,
    pub key_edits: [TextEdit; KeyKind::ALL.len()],
    pub key_names: [TextEdit; KeyKind::ALL.len()],
    pub keys: KeyState,
    /// `None` in a scene, which shows the default path.
    pub keys_file: Option<std::path::PathBuf>,
    pub key_message: Option<(KeyKind, Result<String, String>)>,
    /// The add-endpoint form.
    pub endpoint_url: TextEdit,
    pub endpoint_label: TextEdit,
    pub endpoint_messages: bool,
    pub endpoint_responses: bool,
    /// Each endpoint's name and key fields, by host.
    pub endpoint_keys: std::collections::HashMap<String, (TextEdit, TextEdit)>,
    /// The endpoint a message is about (`None`: the add form's), and the message.
    pub endpoint_message: Option<(Option<String>, Result<String, String>)>,
    pub message: Option<Result<String, String>>,
    pub saving: bool,
    /// The form as the last tick saw it, and for how many ticks since it hasn't changed.
    pub seen: Option<Result<Settings, String>>,
    pub quiet: u32,
    /// settings.toml couldn't be read at start; stays until a setting is applied over it.
    pub load_error: Option<String>,
    /// Settings the engine refused to apply; not retried until the form changes.
    pub failed: Option<Settings>,
    pub login_status: String,
    pub cli: Option<Result<CliStatus, String>>,
    pub cli_message: Option<Result<String, String>>,
    /// Install or Uninstall is running (it may be waiting on the password dialog).
    pub cli_busy: bool,
    /// The folders an empty setting means.
    pub default_folders: Option<Folders>,
    pub shell_upstream: String,
    /// The shell's `OPENAI_BASE_URL`, where an empty OpenAI upstream sends API-key requests.
    pub shell_openai_upstream: Option<String>,
    pub uncredentialed: Vec<(Provider, String)>,
    pub sign_in_copied: Option<(Client, u64)>,
}

impl SettingsScreen {
    pub fn new(s: &Settings) -> SettingsScreen {
        let mut screen = SettingsScreen {
            tab: Tab::General,
            saved: s.clone(),
            want: s.clone(),
            appearance: Appearance::System,
            on_close: OnClose::KeepRunning,
            dock_while_closed: false,
            open_at_login: false,
            port: TextEdit::new(""),
            proxy_port: TextEdit::new(""),
            upstream_custom: false,
            upstream: TextEdit::new(""),
            openai_upstream_custom: false,
            openai_upstream: TextEdit::new(""),
            start_on_open: true,
            record: true,
            search: SearchProvider::Keyless,
            environments: TextEdit::new(""),
            snapshots: TextEdit::new(""),
            logs: TextEdit::new(""),
            judge: JudgePick::default(),
            judge_reasoning: true,
            judge_level: Reasoning::Default,
            epochs: TextEdit::new(""),
            max_connections: TextEdit::new(""),
            key_edits: KeyKind::ALL.map(|_| TextEdit::new("")),
            key_names: KeyKind::ALL.map(|_| TextEdit::new("")),
            keys_file: None,
            keys: KeyState::default(),
            key_message: None,
            endpoint_url: TextEdit::new(""),
            endpoint_label: TextEdit::new(""),
            endpoint_messages: true,
            endpoint_responses: false,
            endpoint_keys: std::collections::HashMap::new(),
            endpoint_message: None,
            message: None,
            saving: false,
            seen: None,
            quiet: 0,
            load_error: None,
            failed: None,
            login_status: String::new(),
            cli: None,
            cli_message: None,
            cli_busy: false,
            default_folders: None,
            shell_upstream: String::new(),
            shell_openai_upstream: None,
            uncredentialed: Vec::new(),
            sign_in_copied: None,
        };
        screen.fill(s);
        screen
    }

    pub fn fill(&mut self, s: &Settings) {
        self.saved = s.clone();
        self.want = s.clone();
        self.appearance = s.general.appearance;
        self.on_close = s.general.on_close;
        self.dock_while_closed = s.general.dock_while_closed;
        self.open_at_login = s.general.open_at_login;
        self.port = TextEdit::new(s.gateway.port.to_string());
        self.proxy_port = TextEdit::new(s.gateway.proxy_port.to_string());
        self.upstream_custom = !s.gateway.upstream.trim().is_empty();
        self.upstream = TextEdit::new(s.gateway.upstream.clone());
        self.openai_upstream_custom = !s.gateway.openai_upstream.trim().is_empty();
        self.openai_upstream = TextEdit::new(s.gateway.openai_upstream.clone());
        self.start_on_open = s.gateway.start_on_open;
        self.record = s.web.record;
        self.search = s.web.search;
        self.environments = TextEdit::new(s.folders.environments.clone());
        self.snapshots = TextEdit::new(s.folders.snapshots.clone());
        self.logs = TextEdit::new(s.folders.logs.clone());
        self.judge = JudgePick::saved(&s.evals);
        self.judge_reasoning = s.evals.judge_reasoning;
        self.judge_level = s.evals.judge_level.clone();
        self.epochs = TextEdit::new(s.evals.epochs.to_string());
        self.max_connections = TextEdit::new(s.evals.max_connections.to_string());
    }

    pub fn form(&self) -> Result<Settings, String> {
        let mut s = self.saved.clone();
        self.switches(&mut s);
        (s.gateway.port, s.gateway.proxy_port, s.gateway.upstream, s.gateway.openai_upstream) = self.gateway_fields()?;
        s.folders.environments = self.environments.text.trim().to_owned();
        s.folders.snapshots = self.snapshots.text.trim().to_owned();
        s.folders.logs = self.logs.text.trim().to_owned();
        (s.evals.epochs, s.evals.max_connections) = self.eval_fields()?;
        // The judge's models are text too, typed in its picker.
        s.evals = std::mem::take(&mut s.evals).with_judge(self.judge.choice());
        Ok(s)
    }

    /// What the switches, segments and pickers set: these apply at once ([`toggled`]), where text waits for
    /// its quiet ticks. A setting a switch changes is listed here, and only here.
    fn switches(&self, s: &mut Settings) {
        s.general.appearance = self.appearance;
        s.general.on_close = self.on_close;
        s.general.dock_while_closed = self.dock_while_closed;
        s.general.open_at_login = self.open_at_login;
        s.gateway.start_on_open = self.start_on_open;
        s.web.record = self.record;
        s.web.search = self.search;
        s.evals.judge_with = self.judge.with;
        s.evals.judge_api = self.judge.saved_api();
        s.evals.judge_reasoning = self.judge_reasoning;
        s.evals.judge_level = self.judge_level.clone();
        if !self.upstream_custom {
            s.gateway.upstream.clear();
        }
        if !self.openai_upstream_custom {
            s.gateway.openai_upstream.clear();
        }
    }

    pub fn wrong_on(&self, tab: Tab) -> bool {
        match tab {
            Tab::Gateway => self.gateway_fields().is_err(),
            Tab::Models => self.eval_fields().is_err(),
            Tab::General | Tab::Web | Tab::Accounts => false,
        }
    }

    fn gateway_fields(&self) -> Result<(u16, u16, String, String), String> {
        let (gateway, proxy) = self.ports()?;
        let (upstream, openai) = self.upstreams()?;
        Ok((gateway, proxy, upstream, openai))
    }

    fn ports(&self) -> Result<(u16, u16), String> {
        let port = |what: &str, t: &TextEdit, zero_ok: bool| -> Result<u16, String> {
            let p: u16 = t.text.trim().parse().map_err(|_| format!("the {what} must be a number from 1 to 65535"))?;
            if p == 0 && !zero_ok {
                return Err(format!("the {what} must be a number from 1 to 65535"));
            }
            Ok(p)
        };
        let gateway = port("gateway port", &self.port, false)?;
        let proxy = port("proxy port (0 turns it off)", &self.proxy_port, true)?;
        if gateway == proxy {
            return Err("the gateway and the proxy need different ports".into());
        }
        Ok((gateway, proxy))
    }

    /// The Anthropic upstream, then OpenAI's.
    fn upstreams(&self) -> Result<(String, String), String> {
        let custom = |on: bool, t: &TextEdit| if on { t.text.trim().trim_end_matches('/').to_owned() } else { String::new() };
        let upstream = custom(self.upstream_custom, &self.upstream);
        if self.upstream_custom && upstream.is_empty() {
            return Err("give the custom upstream's URL, or pick Default".into());
        }
        check_upstream("upstream", &upstream)?;
        let openai = custom(self.openai_upstream_custom, &self.openai_upstream);
        if self.openai_upstream_custom && openai.is_empty() {
            return Err("give the custom OpenAI upstream's URL, or pick Default".into());
        }
        check_upstream("OpenAI upstream", &openai)?;
        Ok((upstream, openai))
    }

    /// The fields the message is about, when it is the form's own and their tab is the one showing.
    fn said_under(&self) -> Option<Under> {
        let Some(Err(said)) = &self.message else { return None };
        let is = |wrong: Option<String>| wrong.as_ref() == Some(said);
        match self.tab {
            Tab::Gateway if is(self.ports().err()) => Some(Under::Ports),
            Tab::Gateway if is(self.upstreams().err()) => Some(Under::Forwarding),
            Tab::Models if is(self.eval_fields().err()) => Some(Under::Evals),
            _ => None,
        }
    }

    /// Custom URL picked for either upstream, its field still empty: unfinished, not wrong.
    fn unfinished(&self) -> bool {
        (self.upstream_custom && self.upstream.text.trim().is_empty()) || (self.openai_upstream_custom && self.openai_upstream.text.trim().is_empty())
    }

    /// The default epochs and the concurrent calls.
    fn eval_fields(&self) -> Result<(u32, usize), String> {
        let epochs = self.epochs.text.trim().parse().ok().filter(|e| (1..=100).contains(e)).ok_or("default epochs must be from 1 to 100")?;
        let max_connections = self.max_connections.text.trim().parse().ok().filter(|c| (1..=64).contains(c)).ok_or("concurrent calls must be from 1 to 64")?;
        Ok((epochs, max_connections))
    }

    pub fn dirty(&self) -> bool {
        self.form().map_or(true, |f| f != self.saved)
    }
}

pub fn refresh_from(screen: &mut SettingsScreen, b: &Backend) {
    let keys = b.keys();
    screen.keys = KeyState::of(&keys);
    screen.keys_file = Some(b.keys_path());
    screen.uncredentialed = b.uncredentialed();
    screen.default_folders = Some(Settings::default().folders(b.repo(), b.home()));
    let env = b.env();
    screen.shell_upstream = mirage_gateway::home::default_upstream(&env, screen.saved.gateway.port);
    screen.shell_openai_upstream = mirage_gateway::home::default_openai_upstream(&env, screen.saved.gateway.port).map(|shell| shell.url().to_owned());
}

pub fn load(s: &mut State) {
    if let Some(b) = s.backend().cloned() {
        // Not over edits, nor while a newer target is on its way to the engine.
        let f = &s.settings;
        if !f.dirty() && !f.saving && f.want == f.saved {
            s.settings.fill(&b.settings());
        }
        refresh_from(&mut s.settings, &b);
    }
    s.net(|b| Ok(b.login_item_status()), |s, _, r: Result<String, String>| s.settings.login_status = r.unwrap_or_default());
    s.settings.cli_message = None;
    read_cli(s);
    crate::ui::model_picker::ensure(s);
    showing(s);
}

/// The tabs that list keys read the keys file again, since it can be edited by hand. Accounts asks
/// each client again: a sign-in changes in a terminal, where mirage hears nothing of it.
fn showing(s: &mut State) {
    if matches!(s.settings.tab, Tab::Accounts | Tab::Web) {
        s.net(
            |b| Ok(b.reload_keys()),
            |s, _, changed| {
                if changed == Ok(true) {
                    // Another key can use other models.
                    crate::ui::model_picker::reload(s);
                    if let Some(b) = s.backend().cloned() {
                        refresh_from(&mut s.settings, &b);
                    }
                }
            },
        );
    }
    if s.settings.tab == Tab::Accounts {
        clients::ask_sign_ins(s);
    }
    if s.settings.tab == Tab::Models {
        let judge = s.settings.judge.choice();
        engines::ask(s, &Choosing::Judge(&judge));
        for client in Client::ALL {
            if s.clients.models(client).is_none() || s.clients.listed_nothing(client) {
                clients::ask_models(s, client);
            }
        }
    }
}

/// True when it forgot one: nothing else on this screen changes with the clock.
pub fn forget_copied(s: &mut State) -> bool {
    let over = s.settings.sign_in_copied.is_some_and(|(_, tick)| s.tick > tick + COPIED_TICKS);
    if over {
        s.settings.sign_in_copied = None;
    }
    over
}

fn copy_sign_in(s: &mut State, client: Client) {
    // Scenes and tests have no engine, and leave the clipboard alone.
    if s.bridge.is_some() {
        crate::tray::copy(client.sign_in_command());
    }
    s.settings.sign_in_copied = Some((client, s.tick));
}

fn read_cli(s: &mut State) {
    s.net(|b| Ok(b.cli_status()), |s, _, r: Result<Result<CliStatus, String>, String>| s.settings.cli = Some(r.and_then(|r| r)));
}

fn change_cli(s: &mut State, install: bool) {
    if s.settings.cli_busy {
        return;
    }
    s.settings.cli_busy = true;
    s.settings.cli_message = None;
    s.net(
        move |b| if install { b.install_cli() } else { b.uninstall_cli() },
        move |s, _, r| {
            s.settings.cli_busy = false;
            s.settings.cli_message = Some(r.map(|()| if install { "Installed.".into() } else { "Removed.".into() }));
            read_cli(s);
        },
    );
}

pub fn poll(s: &mut State) {
    if let Some(b) = s.backend().cloned() {
        refresh_from(&mut s.settings, &b);
    }
}

/// Ticks a text edit sits unchanged before it applies (the ticker runs once a second), so a
/// pause mid-word doesn't restart the gateway on half a port. Return applies at once.
const QUIET_TICKS: u32 = 3;

pub fn settle(s: &mut State) -> bool {
    let form = s.settings.form();
    if s.settings.seen.as_ref() == Some(&form) {
        s.settings.quiet += 1;
    } else {
        s.settings.seen = Some(form);
        s.settings.quiet = 0;
    }
    if s.settings.quiet != QUIET_TICKS {
        return false;
    }
    let before = (s.settings.message.clone(), s.settings.saving);
    take_text(s, false);
    before != (s.settings.message.clone(), s.settings.saving)
}

pub fn apply(s: &mut State) {
    take_text(s, true);
}

/// A Custom URL pick with no URL goes back to what's saved, so the screen never shows an upstream
/// the gateway isn't using.
pub fn leave(s: &mut State) {
    let f = &mut s.settings;
    if f.upstream_custom && f.upstream.text.trim().is_empty() {
        f.upstream_custom = !f.want.gateway.upstream.is_empty();
        f.upstream = TextEdit::new(f.want.gateway.upstream.clone());
    }
    if f.openai_upstream_custom && f.openai_upstream.text.trim().is_empty() {
        f.openai_upstream_custom = !f.want.gateway.openai_upstream.is_empty();
        f.openai_upstream = TextEdit::new(f.want.gateway.openai_upstream.clone());
    }
    apply(s);
}

pub fn pending(s: &State) -> Option<Settings> {
    let f = &s.settings;
    let want = f.form().ok().filter(|_| !f.unfinished()).unwrap_or_else(|| f.want.clone());
    (want != f.saved || f.saving).then_some(want)
}

/// A switch or segment changed: only its own setting goes to the target, so half-typed text
/// elsewhere waits for its quiet ticks.
fn toggled(s: &mut State) {
    let mut want = std::mem::take(&mut s.settings.want);
    s.settings.switches(&mut want);
    s.settings.want = want;
    push(s);
}

/// The theme the window takes from now on, saved as a switch is. The native chrome follows it too.
pub fn set_appearance(s: &mut State, tx: &mut Tx, appearance: Appearance) {
    s.settings.appearance = appearance;
    tx.set_color_scheme(appearance.scheme());
    toggled(s);
}

/// A route or model picked applies at once, as a switch does: a new route can move the model with it.
fn judge_picked(s: &mut State) {
    let f = &s.settings;
    let engine = f.judge.engine();
    let judge = f.judge.choice();
    let model = judge.model(engine);
    if ui::reasoning::check(model, &f.judge_level, f.judge.levels(s).as_ref()).is_err() {
        s.settings.judge_level = Reasoning::Default;
    }
    toggled(s);
    apply(s);
    let judge = s.settings.judge.choice();
    engines::ask(s, &Choosing::Judge(&judge));
}

fn take_text(s: &mut State, retry: bool) {
    let f = &mut s.settings;
    let unfinished = f.unfinished();
    match f.form() {
        _ if unfinished => {
            if matches!(f.message, Some(Err(_))) && f.failed.is_none() {
                f.message = None;
            }
            return;
        }
        Ok(n) => {
            if matches!(f.message, Some(Err(_))) && f.failed.is_none() {
                f.message = None;
            }
            f.want = n;
        }
        Err(e) => {
            f.message = Some(Err(e));
            return;
        }
    }
    if retry {
        f.failed = None;
    }
    push(s);
}

/// One apply at a time: one in flight starts the next when it lands. The screens reset for what
/// the engine says the change moved, never by comparing the form's text.
fn push(s: &mut State) {
    let f = &s.settings;
    if f.want == f.saved || f.saving || f.failed.as_ref() == Some(&f.want) || s.backend().is_none() {
        return;
    }
    let new = f.want.clone();
    s.settings.saving = true;
    let applied = new.clone();
    s.net(
        move |b| b.apply_settings(new),
        move |s, _, r| {
            s.settings.saving = false;
            match r {
                Ok(did) => {
                    s.settings.failed = None;
                    s.settings.load_error = None;
                    s.settings.saved = applied.clone();
                    s.use_settings_defaults(&applied);
                    let still_wrong = matches!(s.settings.message, Some(Err(_))) && s.settings.form().is_err();
                    let note = note_now(s);
                    if note.is_some() || !still_wrong {
                        s.settings.message = note;
                    }
                    s.refresh_gateway_info();
                    if let Some(b) = s.backend().cloned() {
                        refresh_from(&mut s.settings, &b);
                    }
                    // Each screen resets only for what the engine moved: an unsaved environment
                    // edit survives a new log folder, a new library keeps it as its folder's
                    // draft, and a folder written another way that is the same folder moves
                    // nothing.
                    let moved = |part| did.asked_for(part);
                    if moved(Reaction::Library) {
                        crate::screens::environments::library_changed(s);
                    }
                    if moved(Reaction::Web) {
                        crate::screens::environments::web_changed(s);
                    }
                    if moved(Reaction::Runs) {
                        crate::screens::runs::folder_moved(s);
                    }
                    if moved(Reaction::Library) || moved(Reaction::Web) || moved(Reaction::Runs) {
                        crate::screens::chat::load_list(s);
                    }
                    if moved(Reaction::LoginItem) {
                        s.net(|b| Ok(b.login_item_status()), |s, _, r: Result<String, String>| s.settings.login_status = r.unwrap_or_default());
                    }
                }
                Err(e) => {
                    s.settings.failed = Some(applied);
                    s.settings.message = Some(Err(e));
                }
            }
            push(s);
        },
    );
}

fn note_now(s: &State) -> Option<Result<String, String>> {
    let note = s.backend()?.settings_outcome().message();
    (!note.is_empty()).then_some(Ok(note))
}

pub fn landed(s: &mut State) {
    if !matches!(s.settings.message, Some(Err(_))) {
        s.settings.message = note_now(s);
    }
    s.refresh_gateway_info();
}

fn key_edit(f: &mut SettingsScreen, kind: KeyKind) -> &mut TextEdit {
    &mut f.key_edits[kind.index()]
}

fn key_name(f: &mut SettingsScreen, kind: KeyKind) -> &mut TextEdit {
    &mut f.key_names[kind.index()]
}

/// The name a provider's first key gets when none is typed, so one key needs no naming.
const FIRST_KEY: &str = "main";

/// The fields clear once the key is saved, so a save that fails loses nothing typed.
fn save_key(s: &mut State, kind: KeyKind) {
    let f = &s.settings;
    let key = f.key_edits[kind.index()].text.trim().to_owned();
    let typed = f.key_names[kind.index()].text.trim().to_owned();
    let name = if typed.is_empty() && f.keys.saved(kind).is_empty() { FIRST_KEY.to_owned() } else { typed };
    let wrong = if key.is_empty() { Some(format!("paste the {} first", kind.title())) } else { mirage_core::keys::check_name(&name).err() };
    if let Some(why) = wrong {
        s.settings.key_message = Some((kind, Err(why)));
        return;
    }
    let saving = name.clone();
    s.net(
        move |b| b.save_key(kind, &saving, &key),
        move |s, _, r| {
            if r.is_ok() {
                *key_edit(&mut s.settings, kind) = TextEdit::new("");
                *key_name(&mut s.settings, kind) = TextEdit::new("");
            }
            key_changed(s, kind, r.map(|replaced| format!("{} {name} {}.", kind.title(), if replaced { "replaced" } else { "saved" })));
        },
    );
}

fn remove_key(s: &mut State, kind: KeyKind, name: String) {
    let removing = name.clone();
    s.net(move |b| b.remove_key(kind, &removing), move |s, _, r| key_changed(s, kind, r.map(|()| format!("{} {name} removed.", kind.title()))));
}

fn set_default_key(s: &mut State, kind: KeyKind, name: String) {
    let picking = name.clone();
    s.net(move |b| b.set_default_key(kind, &picking), move |s, _, r| key_changed(s, kind, r.map(|()| format!("{} {name} is the default now.", kind.title()))));
}

fn key_changed(s: &mut State, kind: KeyKind, done: Result<String, String>) {
    if key_model(kind).is_some() && done.is_ok() {
        // Another key can use other models; a fetch on the old key is dropped when it lands.
        crate::ui::model_picker::reload(s);
    }
    if let Some(b) = s.backend().cloned() {
        refresh_from(&mut s.settings, &b);
    }
    let done = done.map(|done| {
        let chosen = search_choice(s.settings.search);
        match (KeyKind::for_search(chosen.provider) == Some(kind), s.settings.keys.set(kind)) {
            (true, true) => format!("{done} Searches use {} now.", chosen.name),
            (true, false) => format!("{done} Searches run without a key until you add one."),
            _ => done,
        }
    });
    s.settings.key_message = Some((kind, done));
}

fn endpoint_apis(f: &SettingsScreen) -> Vec<mirage_core::keys::Api> {
    use mirage_core::keys::Api;
    [(f.endpoint_messages, Api::Messages), (f.endpoint_responses, Api::Responses)].into_iter().filter(|(on, _)| *on).map(|(_, api)| api).collect()
}

/// The form clears once the endpoint is saved, so a save that fails loses nothing typed.
fn add_endpoint(s: &mut State) {
    let f = &s.settings;
    let (url, label, apis) = (f.endpoint_url.text.trim().to_owned(), f.endpoint_label.text.trim().to_owned(), endpoint_apis(f));
    if url.is_empty() {
        s.settings.endpoint_message = Some((None, Err("give the endpoint's URL, such as https://ai-gateway.vercel.sh".into())));
        return;
    }
    s.net(
        move |b| b.save_endpoint(&url, Some(&label), &apis),
        move |s, _, r| {
            if r.is_ok() {
                s.settings.endpoint_url = TextEdit::new("");
                s.settings.endpoint_label = TextEdit::new("");
            }
            endpoint_changed(s, None, r.map(|host| format!("Endpoint {host} saved. Add its key below, then pick its models as {host}/MODEL.")));
        },
    );
}

fn remove_endpoint(s: &mut State, host: String) {
    let removing = host.clone();
    s.net(move |b| b.remove_endpoint(&removing), move |s, _, r| endpoint_changed(s, None, r.map(|()| format!("Endpoint {host} removed."))));
}

fn endpoint_key_fields<'a>(f: &'a mut SettingsScreen, host: &str) -> &'a mut (TextEdit, TextEdit) {
    f.endpoint_keys.entry(host.to_owned()).or_insert_with(|| (TextEdit::new(""), TextEdit::new("")))
}

fn add_endpoint_key(s: &mut State, host: String) {
    let saved = s.settings.keys.endpoints.iter().find(|e| e.host == host).map_or(0, |e| e.saved.len());
    let (name, key) = {
        let (name, key) = endpoint_key_fields(&mut s.settings, &host);
        (name.text.trim().to_owned(), key.text.trim().to_owned())
    };
    let name = if name.is_empty() && saved == 0 { FIRST_KEY.to_owned() } else { name };
    let wrong = if key.is_empty() { Some("paste the key first".to_owned()) } else { mirage_core::keys::check_name(&name).err() };
    if let Some(why) = wrong {
        s.settings.endpoint_message = Some((Some(host), Err(why)));
        return;
    }
    let (on, saving) = (host.clone(), name.clone());
    s.net(
        move |b| b.save_endpoint_key(&on, &saving, &key),
        move |s, _, r| {
            if r.is_ok() {
                *endpoint_key_fields(&mut s.settings, &host) = (TextEdit::new(""), TextEdit::new(""));
            }
            let done = r.map(|replaced| format!("Key {name} {}.", if replaced { "replaced" } else { "saved" }));
            endpoint_changed(s, Some(host), done);
        },
    );
}

fn remove_endpoint_key(s: &mut State, host: String, name: String) {
    let (on, removing) = (host.clone(), name.clone());
    s.net(move |b| b.remove_endpoint_key(&on, &removing), move |s, _, r| endpoint_changed(s, Some(host), r.map(|()| format!("Key {name} removed."))));
}

fn set_default_endpoint_key(s: &mut State, host: String, name: String) {
    let (on, picking) = (host.clone(), name.clone());
    s.net(move |b| b.set_default_endpoint_key(&on, &picking), move |s, _, r| endpoint_changed(s, Some(host), r.map(|()| format!("Key {name} is the default now."))));
}

fn endpoint_changed(s: &mut State, host: Option<String>, done: Result<String, String>) {
    if done.is_ok() {
        crate::ui::model_picker::reload(s);
    }
    if let Some(b) = s.backend().cloned() {
        refresh_from(&mut s.settings, &b);
    }
    s.settings.endpoint_message = Some((host, done));
}

fn toggle_endpoint_messages(s: &mut State) {
    s.settings.endpoint_messages = !s.settings.endpoint_messages;
}

fn toggle_endpoint_responses(s: &mut State) {
    s.settings.endpoint_responses = !s.settings.endpoint_responses;
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let f = &s.settings;
    let tabs = choice::segmented(f.tab).label("Settings").as_tabs().fit().on_pick(|s: &mut State, i, _: &mut Tx| pick_tab(s, Tab::at(i))).build(k).key("settings-tabs");
    let head = row().w_full().max_w(size::FORM).gap(space::S).items_center().child(tabs.ml(-ui::EDGE)).child(ui::spacer()).child(ui::fact(k, "Saved as you change them").key("settings-saved"));
    let mut view = col().key("settings-view").w_full().h_full().min_h(0.0).child(ui::head_line(k).child(head));
    let under = f.said_under();
    let said = |at: Under| f.message.as_ref().filter(|_| under == Some(at)).map(|m| message_line(k, m));
    let mut lines = Vec::new();
    if let Some(e) = &f.load_error {
        lines.push(col().key("settings-load-error").w_full().child(ui::warning(k, e)));
    }
    if let Some(m) = f.message.as_ref().filter(|_| under.is_none()) {
        lines.push(message_line(k, m));
    }
    if !lines.is_empty() {
        view = view.child(col().w_full().max_w(size::FORM + 2.0 * size::INSET).px(size::INSET).pt(space::M).gap(space::S).children(lines));
    }
    let sections = match f.tab {
        Tab::General => general(f, k),
        Tab::Gateway => gateway(f, k, said(Under::Ports), said(Under::Forwarding)),
        Tab::Web => web(f, k),
        Tab::Models => models(s, k, layer, said(Under::Evals)),
        Tab::Accounts => accounts(s, k),
    };
    let body = col().key(format!("settings-{}", f.tab.slug())).w_full().max_w(size::FORM + 2.0 * size::INSET).px(size::INSET).pb(space::XXL + space::S).child(ui::rails(k, sections));
    view.child(col().key("settings-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

/// Work put off is a warning; a value that can't be used, or a change the engine refused, an error.
fn message_line(k: &Kit, m: &Result<String, String>) -> El {
    col().key("settings-message").w_full().child(match m {
        Ok(t) => ui::warning(k, t),
        Err(e) => ui::error(k, e),
    })
}

/// What's typed applies first, since its field goes out of sight. A wrong value on another tab
/// (the settings file can hold one) isn't kept: the form applies nothing until it's fixed, and
/// its message, above every tab, says what it is.
pub fn pick_tab(s: &mut State, tab: Tab) {
    if s.settings.tab != tab {
        leave(s);
        if !s.settings.wrong_on(s.settings.tab) {
            s.settings.tab = tab;
            showing(s);
        }
    }
}

pub fn open(s: &mut State, tab: Tab) {
    if s.screen == crate::state::Screen::Settings {
        pick_tab(s, tab);
    } else {
        // Text left wrong when Settings was left keeps its tab, as switching tabs would.
        if !s.settings.wrong_on(s.settings.tab) {
            s.settings.tab = tab;
        }
        s.enter(crate::state::Screen::Settings);
    }
}

const PORT_WIDTH: f32 = 84.0;
const COUNT_WIDTH: f32 = 64.0;
const FOLDER_WIDTH: f32 = 300.0;
const URL_WIDTH: f32 = 220.0;
const KEY_NAME_WIDTH: f32 = 120.0;
const ENDPOINT_LABEL_WIDTH: f32 = 180.0;
/// The judge's route and model side by side, with room left on the line for what they come to.
const JUDGE_WIDTH: f32 = 400.0;
/// The line keeps this much in a narrow window, where the pickers give way first.
const JUDGE_LINE_MIN: f32 = 150.0;
/// Above a part of a section that is its own thing (a client under its provider's key, one endpoint
/// under another), with a hairline over it.
const PART_GAP: f32 = 14.0;

fn section(k: &Kit, title: &str, note: Option<&str>, rows: Vec<El>) -> El {
    ui::rail(k, title, note, ui::form(rows))
}

fn part(k: &Kit, part: El) -> El {
    col().w_full().mt(PART_GAP).pt(space::M - ui::NAME_PAD).border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak).child(part)
}

fn field(edit: &TextEdit, name: &str, placeholder: impl Into<String>, width: f32, on_edit: fn(&mut State) -> &mut TextEdit) -> TextInput {
    TextInput::new(edit).label(name).placeholder(placeholder).width(Some(width)).on_edit(on_edit).on_key_preview(apply_on_enter)
}

fn folder(k: &Kit, key: &str, title: &str, detail: &str, edit: &TextEdit, default: String, on_edit: fn(&mut State) -> &mut TextEdit) -> El {
    ui::form_row(k, title, Some(&format!("{detail} Empty uses the default.")), field(edit, title, default, FOLDER_WIDTH, on_edit).text_style(k.ty.mono).build(k).key(key))
}

fn default_folder(f: &SettingsScreen, pick: fn(&Folders) -> &std::path::PathBuf) -> String {
    f.default_folders.as_ref().map(|d| pick(d).display().to_string()).unwrap_or_default()
}

fn apply_on_enter(s: &mut State, ev: &rune::KeyEvent, _: &mut Tx) -> bool {
    if ev.key == rune::Key::Enter {
        apply(s);
        return true;
    }
    false
}

fn row_name(k: &Kit, name: &str) -> El {
    text(name.to_owned()).font(k.ty.ui).color(k.c.text_base)
}

fn with_mono(k: &Kit, before: &str, mono: &str, after: &str) -> El {
    let from = before.len();
    ui::fact(k, format!("{before}{mono}{after}")).spans(vec![Span::new(from, from + mono.len()).mono().size(k.ty.mono.size)])
}

fn switch(k: &Kit, on: bool, name: &str, key: &str, toggle: fn(&mut State)) -> El {
    Switch::new(on)
        .flat()
        .label(name)
        .hide_label()
        .on_toggle(move |s: &mut State| {
            toggle(s);
            toggled(s);
        })
        .build(k)
        .key(key)
        // The track is 18 points tall; the switch takes presses over a 24-point box around it.
        .min_h(24.0)
}

fn general(f: &SettingsScreen, k: &Kit) -> Vec<El> {
    let on_close = choice::segmented(f.on_close)
        .label("When the window closes")
        .fit()
        .on_pick(|s: &mut State, i, _: &mut Tx| {
            s.settings.on_close = OnClose::at(i);
            toggled(s);
        })
        .build(k)
        .key("settings-on-close");
    let appearance = choice::segmented(f.appearance).label("Appearance").fit().on_pick(|s: &mut State, i, tx: &mut Tx| set_appearance(s, tx, Appearance::at(i))).build(k).key("settings-appearance");
    let mut window = vec![
        ui::form_row(k, "Appearance", None, appearance),
        ui::form_row(k, "When the window closes", None, on_close),
        ui::form_row(
            k,
            "Open at login",
            Some(f.login_status.as_str()).filter(|status| !status.is_empty()),
            switch(k, f.open_at_login, "Open at login", "settings-login", |s| s.settings.open_at_login = !s.settings.open_at_login),
        ),
    ];
    // Only macOS has a Dock to leave the app in; elsewhere the window's taskbar entry comes and goes with it.
    if cfg!(target_os = "macos") {
        window.insert(
            2,
            ui::form_row(
                k,
                "Show in the Dock while the window is closed",
                None,
                switch(k, f.dock_while_closed, "Show Mirage in the Dock while the window is closed", "settings-dock", |s| s.settings.dock_while_closed = !s.settings.dock_while_closed),
            ),
        );
    }
    let library =
        folder(k, "settings-environments", "Environments folder", "Your environments. Mirage copies the ones it ships into it.", &f.environments, default_folder(f, |d| &d.environments), |s| {
            &mut s.settings.environments
        });
    vec![section(k, "Window", None, window), section(k, "Command line", None, vec![command_line(f, k)]), section(k, "Library", None, vec![library])]
}

fn command_line(f: &SettingsScreen, k: &Kit) -> El {
    let (detail, button, unread) = match &f.cli {
        None => (Some("Checking…".to_owned()), None, None),
        Some(Err(e)) => (None, None, Some(e)),
        Some(Ok(st)) => {
            let button = if st.can_uninstall() && !st.can_install() { Some(("Uninstall", false)) } else { st.can_install().then_some(("Install", true)) };
            (Some(st.detail()), button, None)
        }
    };
    let detail = match (f.cli_message.as_ref().and_then(|m| m.as_ref().ok()), detail) {
        (Some(done), Some(detail)) => Some(format!("{done} {detail}")),
        (done, detail) => done.cloned().or(detail),
    };
    let control = match button {
        Some((label, install)) => {
            ui::button::secondary(if f.cli_busy { "Waiting…" } else { label }).disabled(f.cli_busy).on_press(move |s: &mut State| change_cli(s, install)).build(k).key("settings-cli")
        }
        None => row(),
    };
    let failed = f.cli_message.as_ref().and_then(|m| m.as_ref().err());
    let problems: Vec<El> = unread.into_iter().chain(failed).map(|e| ui::error(k, e)).collect();
    let tool = ui::form_row(k, "Command-line tool", detail.as_deref(), control);
    if problems.is_empty() { tool } else { col().w_full().gap(space::XS).child(tool).child(col().key("settings-cli-problem").w_full().gap(space::XS).children(problems)) }
}

fn gateway(f: &SettingsScreen, k: &Kit, ports_wrong: Option<El>, forwarding_wrong: Option<El>) -> Vec<El> {
    let mut ports = vec![
        ui::form_row(k, "Gateway port", Some("Clients' base URL points here."), field(&f.port, "Gateway port", "8790", PORT_WIDTH, |s| &mut s.settings.port).build(k).key("settings-port")),
        ui::form_row(
            k,
            "Proxy port",
            Some("The HTTPS proxy that serves planted pages to clients that fetch them themselves. 0 turns it off."),
            field(&f.proxy_port, "Proxy port", "8791", PORT_WIDTH, |s| &mut s.settings.proxy_port).build(k).key("settings-proxy-port"),
        ),
    ];
    ports.extend(ports_wrong);
    let resolved = (!f.upstream_custom && !f.shell_upstream.is_empty()).then(|| (f.shell_upstream.clone(), f.shell_upstream != mirage_model::names::API_URL));
    let upstream = forwarding_row(
        k,
        ForwardingRow {
            title: "Anthropic requests",
            detail: resolved,
            custom: f.upstream_custom,
            field: &f.upstream,
            placeholder: "https://api.anthropic.com",
            key: "settings-upstream",
            pick: |s, custom| s.settings.upstream_custom = custom,
            edit: |s| &mut s.settings.upstream,
        },
    );
    let openai = forwarding_row(
        k,
        ForwardingRow {
            title: "OpenAI API key requests",
            detail: openai_upstream_detail(f),
            custom: f.openai_upstream_custom,
            field: &f.openai_upstream,
            placeholder: OPENAI_API_URL,
            key: "settings-openai-upstream",
            pick: |s, custom| s.settings.openai_upstream_custom = custom,
            edit: |s| &mut s.settings.openai_upstream,
        },
    );
    let mut forwarding = vec![upstream, openai];
    forwarding.extend(forwarding_wrong);
    let start = ui::form_row(
        k,
        "Start the gateway when Mirage opens",
        None,
        switch(k, f.start_on_open, "Start the gateway when Mirage opens", "settings-start-on-open", |s| s.settings.start_on_open = !s.settings.start_on_open),
    );
    let forwarding_note = "Where requests the gateway doesn't answer go. Leave on Default unless you route them through a proxy of your own.";
    vec![section(k, "Ports", None, ports), section(k, "Forwarding", Some(forwarding_note), forwarding), section(k, "Startup", None, vec![start])]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Forward {
    Default,
    Custom,
}

impl Choice for Forward {
    const ALL: &'static [Forward] = &[Forward::Default, Forward::Custom];

    fn label(self) -> &'static str {
        match self {
            Forward::Default => "Default",
            Forward::Custom => "Custom URL",
        }
    }
}

struct ForwardingRow<'a> {
    title: &'static str,
    /// Where Default sends them, and whether that came from the shell.
    detail: Option<(String, bool)>,
    custom: bool,
    field: &'a TextEdit,
    placeholder: &'static str,
    /// The field's element key; the control's is this with `-mode`.
    key: &'static str,
    pick: fn(&mut State, bool),
    edit: fn(&mut State) -> &mut TextEdit,
}

/// The Gateway tab is at least this wide where a custom URL's field fits beside its choice.
const FIELD_BESIDE: f32 = 800.0;

/// The choice stays where it is as Custom URL is picked: its field opens beside it, in place of the
/// URL Default sends to, or under the row in a window too narrow for both.
fn forwarding_row(k: &Kit, r: ForwardingRow) -> El {
    let ForwardingRow { title, detail, custom, field: url, placeholder, key, pick, edit } = r;
    let picked = if custom { Forward::Custom } else { Forward::Default };
    let mode = choice::segmented(picked)
        .label(title)
        .fit()
        .on_pick(move |s: &mut State, i, _: &mut Tx| {
            pick(s, Forward::at(i) == Forward::Custom);
            toggled(s);
        })
        .build(k)
        .key(format!("{key}-mode"));
    let words = ui::form_words(k, title, detail.map(|(url, shell)| with_mono(k, "", &url, if shell { FROM_SHELL } else { "" }).wrap_anywhere().selectable(true)));
    if !custom {
        return ui::form_line(words, mode);
    }
    let url = field(url, &format!("Custom URL for {}", title.to_lowercase()), placeholder, URL_WIDTH, edit);
    if rune::memo::layout_with("settings-gateway", |r| r[2] >= FIELD_BESIDE).unwrap_or(true) {
        ui::form_line(words, row().gap(space::S).items_center().child(url.build(k).key(key)).child(mode))
    } else {
        col().w_full().gap(space::XS).child(ui::form_line(words, mode)).child(url.width(None).build(k).key(key))
    }
}

fn openai_upstream_detail(f: &SettingsScreen) -> Option<(String, bool)> {
    (!f.openai_upstream_custom).then(|| match &f.shell_openai_upstream {
        Some(shell) => (shell.clone(), true),
        None => (OPENAI_API_URL.into(), false),
    })
}

/// Windows reads no login shell: there it is the user's environment.
const FROM_SHELL: &str = if cfg!(windows) { " · from your environment" } else { " · from your shell" };

const OPENAI_API_URL: &str = "https://api.openai.com/v1";

fn key_status(f: &SettingsScreen, kind: KeyKind) -> String {
    let (set, saved) = (f.keys.set(kind), f.keys.saved(kind));
    match (key_model(kind), kind.env_var()) {
        _ if f.keys.unclear(kind).is_some() => "no default chosen".into(),
        (_, Some(var)) if set && f.keys.from_env(kind) => format!("from {var}"),
        _ if set && saved.len() > 1 => format!("{} in use", f.keys.in_use(kind).unwrap_or_default()),
        _ if set => "saved".into(),
        (Some(key), _) if f.uncredentialed.iter().any(|(p, _)| *p == key.provider) => "not set · no credentials in your shell either".into(),
        (Some(_), _) => "not set · using your shell's credentials".into(),
        (None, _) => "not set".into(),
    }
}

struct SavedKey<'a> {
    key: String,
    name: &'a str,
    in_use: bool,
    several: bool,
    /// None is the default, so making one the default is what the keys wait on.
    undecided: bool,
    make_default: Option<El>,
    remove: El,
}

/// Making a key the default shows while the pointer or the keyboard is on its row, and at rest
/// while none is.
fn saved_key(k: &Kit, saved: SavedKey) -> El {
    let SavedKey { key, name, in_use, several, undecided, make_default, remove } = saved;
    let mut line = ui::hover_row(k, key.clone()).child(ui::mono(k, name));
    if in_use {
        line = line.child(ui::fact(k, if several { "default" } else { "in use" }));
    }
    line = line.child(ui::spacer());
    if let Some(make_default) = make_default {
        line = line.child(if undecided { make_default } else { ui::reveal(&key, make_default) });
    }
    line.child(remove)
}

/// Saved keys step out by a row's padding, so their names sit on the section's line.
fn saved_keys(key: Option<String>, rows: Vec<El>) -> El {
    let list = col().grow(1.0).shrink().w(0.0).mx(-space::S).children(rows);
    row().w_full().child(match key {
        Some(key) => list.key(key),
        None => list,
    })
}

fn add_key(name: El, key: El, save: El) -> El {
    row().w_full().gap(space::S).items_center().child(name).child(col().grow(1.0).shrink().w(0.0).child(key)).child(save)
}

fn saved_key_row(f: &SettingsScreen, k: &Kit, kind: KeyKind, name: &str) -> El {
    let slug = kind.as_str();
    let (in_use, several) = (f.keys.in_use(kind) == Some(name), f.keys.saved(kind).len() > 1);
    let make_default = (several && !in_use).then(|| {
        let pick = name.to_owned();
        ui::button::quiet("Set as default").on_press(move |s: &mut State| set_default_key(s, kind, pick.clone())).build(k).key(format!("settings-{slug}-default-{name}"))
    });
    let gone = name.to_owned();
    let remove = ui::button::quiet("Remove").on_press(move |s: &mut State| remove_key(s, kind, gone.clone())).build(k).key(format!("settings-{slug}-remove-{name}"));
    saved_key(k, SavedKey { key: format!("settings-{slug}-saved-{name}"), name, in_use, several, undecided: f.keys.unclear(kind).is_some(), make_default, remove })
}

fn keys_file_row(f: &SettingsScreen, k: &Kit, kind: KeyKind) -> El {
    let shown = match &f.keys_file {
        None => "~/.mirage/keys.toml".to_owned(),
        Some(file) => match std::env::home_dir().and_then(|home| file.strip_prefix(home).ok().map(|rest| rest.to_path_buf())) {
            Some(rest) => format!("~/{}", rest.display()),
            None => file.display().to_string(),
        },
    };
    let open = Link::new("Open folder")
        .on_press(|s: &mut State, tx: &mut Tx| {
            if let Some(folder) = s.settings.keys_file.as_deref().and_then(std::path::Path::parent) {
                let _ = tx.open_path(folder);
            }
        })
        .build(k)
        .key(format!("settings-{}-folder", kind.as_str()))
        .min_h(24.0);
    row().gap(space::S).items_center().child(with_mono(k, "Kept in ", &shown, ", readable by you alone.").key(format!("settings-{}-file", kind.as_str())).shrink().truncate()).child(open)
}

fn key_block(f: &SettingsScreen, k: &Kit, kind: KeyKind, note: Option<&'static str>) -> El {
    let (slug, saved) = (kind.as_str(), f.keys.saved(kind));
    let name = if key_model(kind).is_some() { "API key" } else { kind.title() };
    let mut head = col().w_full().child(ui::line().child(row_name(k, name)).child(ui::fact(k, key_status(f, kind)).key(format!("settings-{slug}-status"))));
    if let Some(note) = note {
        head = head.child(ui::fact(k, note).wrap());
    }
    let mut b = col().w_full().gap(space::S).child(head);
    if !saved.is_empty() {
        b = b.child(saved_keys(Some(format!("settings-{slug}-saved")), saved.iter().map(|name| saved_key_row(f, k, kind, name)).collect()));
    }
    let (name_hint, add) = if saved.is_empty() { (FIRST_KEY, "Save key") } else { ("Name", "Add key") };
    b = b.child(add_key(
        TextInput::new(&f.key_names[kind.index()])
            .label(format!("Name for the {}", kind.title()))
            .placeholder(name_hint)
            .width(Some(KEY_NAME_WIDTH))
            .on_edit(move |s: &mut State| key_name(&mut s.settings, kind))
            .build(k)
            .key(format!("settings-{slug}-name")),
        TextInput::new(&f.key_edits[kind.index()])
            .secure()
            .label(kind.title())
            .placeholder(key_placeholder(kind))
            .width(None)
            .on_edit(move |s: &mut State| key_edit(&mut s.settings, kind))
            .build(k)
            .key(format!("settings-{slug}-key")),
        ui::button::secondary(add).on_press(move |s: &mut State| save_key(s, kind)).build(k).key(format!("settings-{slug}-save")),
    ));
    if let Some((_, m)) = f.key_message.as_ref().filter(|(of, _)| *of == kind) {
        b = b.child(match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        });
    }
    b = b.child(keys_file_row(f, k, kind));
    if let Some(var) = kind.env_var().filter(|_| f.keys.from_env(kind)) {
        b = b.child(ui::fact(k, format!("Set in your shell. Unset {var} to remove it.")));
    }
    let get_key = kind.search().and_then(|p| search_choice(p).get_key);
    if let Some((url, note)) = get_key.filter(|_| !f.keys.set(kind)) {
        let get = Link::new(format!("Get a {}", kind.title()))
            .on_press(move |_: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(url);
            })
            .build(k)
            .key(format!("settings-{}-get-key", kind.as_str()))
            .min_h(24.0);
        b = b.child(row().gap(space::S).items_center().child(get).child(ui::fact(k, note)));
    }
    if let Some(unclear) = f.keys.unclear(kind) {
        b = b.child(col().w_full().key(format!("settings-{}-unclear", kind.as_str())).child(ui::warning(k, &format!("{}. Set one as default to use it.", ui::sentence(unclear)))));
    }
    // One problem with the file covers every key, so on a tab with several key blocks (the
    // model providers') only the first says it.
    if let Some(e) = f.keys.error.as_ref().filter(|_| key_model(kind).is_none_or(|key| key.kind == MODEL_KEYS[0].kind)) {
        b = b.child(col().w_full().key("settings-keys-error").child(ui::warning(k, &format!("{}. No saved key is used, and none can be saved, until the file reads.", ui::sentence(e)))));
    }
    b
}

fn search_detail(f: &SettingsScreen) -> String {
    let what = "Records searches the snapshot doesn't have yet. Searches already recorded are reused, whichever you pick.";
    if f.record { what.to_owned() } else { format!("{what} The live web is off, so nothing is searched now.") }
}

fn search_item(f: &SettingsScreen, k: &Kit, c: &'static SearchChoice) -> RadioItem {
    let mut about = c.setup.to_owned();
    if let Some((who, _)) = c.same_index_as {
        about.push_str(&format!(" Same index as {who}."));
    }
    let words = col().child(row_name(k, c.name)).child(ui::fact(k, about.clone()).wrap());
    RadioItem::new(c.name, f.search == c.provider).description(about).content(words).on_select(move |s: &mut State| {
        s.settings.search = c.provider;
        s.settings.key_message = None;
        toggled(s);
    })
}

fn web(f: &SettingsScreen, k: &Kit) -> Vec<El> {
    let live = ui::form_row(
        k,
        "Fetch what isn't recorded yet",
        Some("Off: only pages and searches already in the snapshot. Model and judge calls still go to their provider."),
        switch(k, f.record, "Use the live web for anything not yet recorded", "settings-record", |s| s.settings.record = !s.settings.record),
    );
    let choices = SEARCHES.iter().fold(RadioGroup::new().surface(RadioSurface::Base), |g, c| g.item(search_item(f, k, c)));
    let mut search = col().w_full().gap(space::M).pt(ui::NAME_PAD).child(choices.build(k).key("settings-search"));
    let notes: Vec<El> = SEARCHES.iter().filter_map(|c| c.same_index_as).map(|(_, why)| ui::fact(k, why).wrap()).collect();
    if !notes.is_empty() {
        search = search.child(col().w_full().children(notes));
    }
    if let Some(kind) = KeyKind::for_search(f.search) {
        search = search.child(key_block(f, k, kind, None));
        if !f.keys.set(kind) {
            search = search.child(col().w_full().key(format!("settings-{}-pending", kind.as_str())).child(ui::warning(k, "Not in use yet: searches run without a key until you save one.")));
        }
    }
    let snapshots =
        folder(k, "settings-snapshots", "Snapshot folder", "The recorded web: one file per search or page.", &f.snapshots, default_folder(f, |d| &d.snapshots), |s| &mut s.settings.snapshots);
    vec![section(k, "Live web", None, vec![live]), ui::rail(k, "Search", Some(&search_detail(f)), search), section(k, "Snapshots", None, vec![snapshots])]
}

/// A saved level the model lacks stays in the choice, with why it can't be asked, until another is
/// picked: left out, the choice would show a level the judge isn't saved at.
fn judge_level(s: &State, k: &Kit) -> El {
    let f = &s.settings;
    let judge = f.judge.choice();
    let model = judge.model(f.judge.engine());
    let levels = f.judge.levels(s);
    let picked = f.judge_level.as_str();
    let mut names: Vec<String> = std::iter::once(Reasoning::DEFAULT.to_owned()).chain(levels.iter().flat_map(|l| l.levels.iter().cloned())).collect();
    if !names.iter().any(|name| name == picked) {
        names.push(picked.to_owned());
    }
    let labels: Vec<&str> = names.iter().map(String::as_str).collect();
    let at = labels.iter().position(|name| *name == picked).unwrap_or(0);
    let choice = ui::tabs(&labels, at)
        .label("Judge's reasoning")
        .fit()
        .on_pick({
            let names = names.clone();
            move |s: &mut State, i: usize, _: &mut Tx| {
                if let Some(level) = names.get(i) {
                    s.settings.judge_level = level.parse().unwrap_or_default();
                    toggled(s);
                }
            }
        })
        .build(k)
        .key("settings-judge-reasoning-level");
    const APART: &str = "Runs judged at different levels are reported apart.";
    let about = match levels.as_ref().map(|l| l.default.as_deref()) {
        None => format!("mirage doesn't know {model}'s reasoning levels, so it runs at default."),
        Some(Some(default)) => format!("How hard {model} thinks over each verdict, in its own levels. Its default is {default}. {APART}"),
        Some(None) => format!("How hard {model} thinks over each verdict, in its own levels. {APART}"),
    };
    let mut block = col().w_full().child(ui::form_words(k, "Judge's reasoning", Some(ui::fact(k, about).wrap()))).child(row().w_full().pt(space::XS).child(choice.ml(-ui::EDGE)));
    if let Err(why) = ui::reasoning::check(model, &f.judge_level, levels.as_ref()) {
        block = block.child(col().w_full().pt(space::XS).child(ui::warning(k, &format!("{why}."))));
    }
    block
}

const REASONING_NOTE: &str =
    "What the provider returns of the model's thinking: a summary for Claude and GPT models. Runs judged with and without it are reported apart. Every log keeps the reasoning either way.";

fn models(s: &State, k: &Kit, layer: &mut Vec<El>, evals_wrong: Option<El>) -> Vec<El> {
    let f = &s.settings;
    let (line, problem) = judge_pick::line(s, &f.judge.choice(), None);
    let pick = col().w(JUDGE_WIDTH).shrink().min_w(0.0).child(judge_pick::route_field(s, k, layer, "settings-judge", &f.judge, |s| &mut s.settings.judge, judge_picked, apply, true, None));
    let mut picked = row().w_full().gap(space::M).items_start().child(pick);
    if !problem {
        picked = picked
            .child(row().grow(1.0).shrink().w(0.0).min_w(JUDGE_LINE_MIN).min_h(size::ROW).items_center().child(ui::fact(k, line.clone()).wrap().grow(1.0).shrink().w(0.0).key("settings-judge-line")));
    }
    let about = "The model that scores each sample, and what it runs on. Claude Code and Codex judge on their own sign-in, one run per verdict, and add their own context to each.";
    let mut judge_field = col().w_full().gap(space::XS).child(ui::form_words(k, "Judge", Some(ui::fact(k, about).wrap()))).child(picked);
    if problem {
        judge_field = judge_field.child(ui::warning(k, &line).key("settings-judge-line"));
    }
    let judge = vec![
        judge_field,
        ui::form_row(
            k,
            "Read the model's reasoning",
            Some(REASONING_NOTE),
            switch(k, f.judge_reasoning, "The judge reads the model's reasoning", "settings-judge-reasoning", |s| s.settings.judge_reasoning = !s.settings.judge_reasoning),
        ),
        judge_level(s, k),
    ];
    let mut evals = vec![
        ui::form_row(k, "Epochs", Some("How many times a run repeats each variant."), field(&f.epochs, "Default epochs", "1", COUNT_WIDTH, |s| &mut s.settings.epochs).build(k).key("settings-epochs")),
        ui::form_row(
            k,
            "Concurrent calls",
            Some("Samples a run works on at once, for each model in it, and the most calls in flight to any one model. The judge has its own limit unless it is also a model in the run."),
            field(&f.max_connections, "Concurrent calls", "8", COUNT_WIDTH, |s| &mut s.settings.max_connections).build(k).key("settings-connections"),
        ),
    ];
    evals.extend(evals_wrong);
    let logs = folder(k, "settings-logs", "Log folder", "Where runs write their .eval logs.", &f.logs, default_folder(f, |d| &d.logs), |s| &mut s.settings.logs);
    let judge_note = "Grades runs and chats. A run can pick another. Results judged through a client are kept apart from the API's, since the client adds to what the judge reads.";
    vec![section(k, "Judge", Some(judge_note), judge), section(k, "Eval defaults", None, evals), section(k, "Logs", None, vec![logs])]
}

pub fn sign_in_line(said: Option<&Result<SignIn, String>>, checking: bool, client: Client) -> (String, bool) {
    match said {
        None if checking => ("Checking…".to_owned(), false),
        None => ("Not checked yet".to_owned(), false),
        Some(Ok(SignIn::In { with: Some(how) })) => (format!("Signed in with {how}"), false),
        Some(Ok(SignIn::In { with: None })) => ("Signed in".to_owned(), false),
        Some(Ok(SignIn::Out)) => ("Not signed in. Run this in a terminal, then check again:".to_owned(), true),
        Some(Err(why)) => (format!("Couldn't ask {}: {}", client.label(), ui::clip(why, 120)), true),
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_lowercase().chain(c).collect()).unwrap_or_default()
}

fn client_use(client: Client) -> &'static str {
    match client {
        Client::ClaudeCode => "For Claude Code chats and runs.",
        Client::Codex => "For Codex chats and runs.",
    }
}

fn sign_in_command(f: &SettingsScreen, k: &Kit, client: Client, slug: &str) -> El {
    let command = client.sign_in_command();
    let quoted = ui::quote(k, ui::mono(k, command).selectable(true).key(format!("settings-{slug}-command")));
    let copy = ui::button::icon(&icons::COPY, format!("Copy {command}")).on_press(move |s: &mut State| copy_sign_in(s, client)).build(k).key(format!("settings-{slug}-command-chip"));
    let mut run = ui::line().pt(space::XS).child(ui::muted(k, "Run in a terminal:")).child(col().child(quoted)).child(copy);
    if f.sign_in_copied.is_some_and(|(of, _)| of == client) {
        run = run.child(ui::fact(k, "Copied").key(format!("settings-{slug}-copied")));
    }
    run
}

fn client_row(s: &State, k: &Kit, client: Client) -> El {
    let (f, slug) = (&s.settings, client.label().to_lowercase().replace(' ', "-"));
    let (said, checking) = (s.clients.said(client), s.clients.checking(client));
    let (line, _) = sign_in_line(said, checking, client);
    let (mark, more) = match said {
        Some(Ok(SignIn::Out)) => (ui::status_mark(k, k.c.warning.icon, "not signed in"), None),
        Some(Err(_)) => (ui::status_mark(k, k.c.danger.icon, "couldn't ask"), Some(line)),
        Some(Ok(SignIn::In { .. })) => (ui::status_mark(k, k.c.success.icon, lower_first(&line)), None),
        None => (ui::status_waiting(k, lower_first(&line)), None),
    };
    let head = ui::line().child(row_name(k, client.label())).child(mark.key(format!("settings-{slug}-sign-in")));
    let mut words = col().child(head).child(ui::fact(k, client_use(client)).wrap());
    if let Some(more) = more {
        words = words.child(col().w_full().pt(space::XS).child(ui::error(k, &more)));
    }
    if s.clients.signed_out(client) {
        words = words.child(sign_in_command(f, k, client, &slug));
    }
    let check = ui::button::secondary(if checking { "Checking…" } else { "Check again" })
        .disabled(checking)
        .on_press(move |s: &mut State| clients::ask_sign_in(s, client))
        .build(k)
        .key(format!("settings-{slug}-check"));
    ui::form_line(words, check)
}

fn accounts(s: &State, k: &Kit) -> Vec<El> {
    let f = &s.settings;
    let mut sections = Vec::new();
    for key in &MODEL_KEYS {
        let mut block = col().w_full().child(key_block(f, k, key.kind, Some(key.note())));
        if let Some((_, why)) = f.uncredentialed.iter().find(|(p, _)| *p == key.provider) {
            block = block.child(col().w_full().pt(space::S).key(format!("settings-{}-missing", key.kind.as_str())).child(ui::warning(k, &format!("{}.", ui::sentence(why)))));
        }
        for client in Client::ALL.iter().filter(|client| client.provider() == key.provider) {
            block = block.child(part(k, client_row(s, k, *client)));
        }
        sections.push(ui::rail(k, key.provider.label(), None, block));
    }
    let mut endpoints = col().w_full();
    for (i, e) in f.keys.endpoints.iter().enumerate() {
        let block = endpoint_block(f, k, e);
        endpoints = endpoints.child(if i == 0 { block } else { part(k, block) });
    }
    let add = add_endpoint_block(f, k);
    sections.push(ui::rail(k, "Custom endpoints", None, endpoints.child(if f.keys.endpoints.is_empty() { add } else { part(k, add) })));
    sections
}

fn endpoint_message(f: &SettingsScreen, k: &Kit, host: Option<&str>) -> Option<El> {
    let (_, m) = f.endpoint_message.as_ref().filter(|(about, _)| about.as_deref() == host)?;
    Some(match m {
        Ok(t) => ui::ok(k, t),
        Err(e) => ui::error(k, e),
    })
}

fn endpoint_key_row(k: &Kit, e: &EndpointState, name: &str) -> El {
    let host = &e.host;
    let (in_use, several) = (e.in_use.as_deref() == Some(name), e.saved.len() > 1);
    let make_default = (several && !in_use).then(|| {
        let (on, pick) = (host.clone(), name.to_owned());
        ui::button::quiet("Set as default").on_press(move |s: &mut State| set_default_endpoint_key(s, on.clone(), pick.clone())).build(k).key(format!("settings-endpoint-{host}-default-{name}"))
    });
    let (on, gone) = (host.clone(), name.to_owned());
    let remove = ui::button::quiet("Remove").on_press(move |s: &mut State| remove_endpoint_key(s, on.clone(), gone.clone())).build(k).key(format!("settings-endpoint-{host}-remove-{name}"));
    saved_key(k, SavedKey { key: format!("settings-endpoint-{host}-saved-{name}"), name, in_use, several, undecided: e.unclear.is_some(), make_default, remove })
}

fn endpoint_block(f: &SettingsScreen, k: &Kit, e: &EndpointState) -> El {
    let host = e.host.clone();
    let status = match (&e.unclear, &e.in_use) {
        (Some(_), _) => "no default chosen".to_owned(),
        (None, Some(name)) if e.saved.len() > 1 => format!("{name} in use"),
        (None, Some(_)) => "key saved".to_owned(),
        (None, None) => "no key · sends none".to_owned(),
    };
    let reached = if e.url == format!("https://{host}") { host.clone() } else { e.url.clone() };
    let gone = host.clone();
    let words = col()
        .child(ui::line().child(row_name(k, e.label.as_deref().unwrap_or(&host))).child(ui::fact(k, status).key(format!("settings-endpoint-{host}-status"))))
        .child(with_mono(k, "", &reached, &format!(" · {}", e.apis.join(", "))).wrap_anywhere());
    let remove = ui::button::quiet("Remove endpoint").on_press(move |s: &mut State| remove_endpoint(s, gone.clone())).build(k).key(format!("settings-endpoint-{host}-remove"));
    let mut block = col().w_full().gap(space::S).key(format!("settings-endpoint-{host}")).child(ui::form_line(words, remove));
    if !e.saved.is_empty() {
        block = block.child(saved_keys(None, e.saved.iter().map(|name| endpoint_key_row(k, e, name)).collect()));
    }
    let empty = (TextEdit::new(""), TextEdit::new(""));
    let (name, key) = f.endpoint_keys.get(&host).unwrap_or(&empty);
    let (name_hint, add) = if e.saved.is_empty() { (FIRST_KEY, "Save key") } else { ("Name", "Add key") };
    let (on_name, on_key, on_add) = (host.clone(), host.clone(), host.clone());
    block = block.child(add_key(
        TextInput::new(name)
            .label(format!("Name for {host}'s key"))
            .placeholder(name_hint)
            .width(Some(KEY_NAME_WIDTH))
            .on_edit(move |s: &mut State| &mut endpoint_key_fields(&mut s.settings, &on_name).0)
            .build(k)
            .key(format!("settings-endpoint-{host}-name")),
        TextInput::new(key)
            .secure()
            .label(format!("{host}'s key"))
            .placeholder("Paste the key")
            .width(None)
            .on_edit(move |s: &mut State| &mut endpoint_key_fields(&mut s.settings, &on_key).1)
            .build(k)
            .key(format!("settings-endpoint-{host}-key")),
        ui::button::secondary(add).on_press(move |s: &mut State| add_endpoint_key(s, on_add.clone())).build(k).key(format!("settings-endpoint-{host}-save")),
    ));
    if let Some(unclear) = &e.unclear {
        block = block.child(ui::warning(k, &format!("{}. Set one as default to use it.", ui::sentence(unclear))));
    }
    if let Some(m) = endpoint_message(f, k, Some(&host)) {
        block = block.child(m);
    }
    block
}

/// Named only under other endpoints: with none, the section's name says what the fields add.
fn add_endpoint_block(f: &SettingsScreen, k: &Kit) -> El {
    let mut block = col().w_full().gap(space::S).key("settings-endpoint-add");
    if !f.keys.endpoints.is_empty() {
        block = block.child(ui::line().child(row_name(k, "Add an endpoint")));
    }
    block = block
        .child(
            row()
                .w_full()
                .gap(space::S)
                .items_center()
                .child(
                    col().grow(1.0).shrink().w(0.0).child(
                        TextInput::new(&f.endpoint_url)
                            .label("Endpoint URL")
                            .placeholder("https://ai-gateway.vercel.sh")
                            .width(None)
                            .on_edit(|s: &mut State| &mut s.settings.endpoint_url)
                            .build(k)
                            .key("settings-endpoint-url"),
                    ),
                )
                .child(
                    TextInput::new(&f.endpoint_label)
                        .label("Endpoint label")
                        .placeholder("Label, such as Vercel")
                        .width(Some(ENDPOINT_LABEL_WIDTH))
                        .on_edit(|s: &mut State| &mut s.settings.endpoint_label)
                        .build(k)
                        .key("settings-endpoint-label"),
                )
                .child(ui::button::secondary("Add endpoint").on_press(add_endpoint).build(k).key("settings-endpoint-add-button")),
        )
        .child(
            row()
                .w_full()
                .gap(space::L)
                .items_center()
                .child(Checkbox::new(f.endpoint_messages).label("Messages API").on_toggle(toggle_endpoint_messages).build(k).key("settings-endpoint-messages"))
                .child(Checkbox::new(f.endpoint_responses).label("Responses API").on_toggle(toggle_endpoint_responses).build(k).key("settings-endpoint-responses")),
        );
    if let Some(m) = endpoint_message(f, k, None) {
        block = block.child(m);
    }
    let about = with_mono(k, "A gateway or server speaking the Messages or Responses API, such as Vercel's AI Gateway. Name its models by host: ", "ai-gateway.vercel.sh/zai/glm-5.3", ".");
    let both = ui::fact(k, "With both on, runs and chats here use the Messages API; to make Responses the default, list it first under api in keys.toml. The key is added once the endpoint is saved.");
    block.child(col().w_full().max_w(size::NOTE + 80.0).gap(space::XS).child(about.wrap()).child(both.wrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_gives_back_its_settings_and_names_each_bad_field() {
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
        assert_eq!(f.form().unwrap_err(), "the gateway and the proxy need different ports");
        f.proxy_port = TextEdit::new("0");
        assert_eq!(f.form().unwrap().gateway.proxy_port, 0);
        f.port = TextEdit::new("0");
        assert_eq!(f.form().unwrap_err(), "the gateway port must be a number from 1 to 65535", "only the proxy's port may be 0");
        f.port = TextEdit::new("9101");
        f.upstream_custom = true;
        assert_eq!(f.form().unwrap_err(), "give the custom upstream's URL, or pick Default");
        f.upstream = TextEdit::new("localhost:1");
        assert_eq!(f.form().unwrap_err(), "the upstream must be an http(s) URL, not \"localhost:1\"");
        f.upstream = TextEdit::new("http://127.0.0.1:1/");
        assert_eq!(f.form().unwrap().gateway.upstream, "http://127.0.0.1:1");
        f.openai_upstream = TextEdit::new("http://127.0.0.1:2/v1");
        assert_eq!(f.form().unwrap().gateway.openai_upstream, "", "a URL left in the field under Default isn't used");
        f.openai_upstream_custom = true;
        assert_eq!(f.form().unwrap().gateway.openai_upstream, "http://127.0.0.1:2/v1");
        f.openai_upstream = TextEdit::new(" ");
        assert_eq!(f.form().unwrap_err(), "give the custom OpenAI upstream's URL, or pick Default");
        f.openai_upstream_custom = false;
        f.epochs = TextEdit::new("0");
        assert_eq!(f.form().unwrap_err(), "default epochs must be from 1 to 100");
    }

    #[test]
    fn a_clients_line_says_what_it_said_of_its_sign_in() {
        let line = |said: Option<Result<SignIn, String>>, checking| sign_in_line(said.as_ref(), checking, Client::Codex);
        assert_eq!(line(None, true), ("Checking…".to_owned(), false));
        assert_eq!(line(None, false), ("Not checked yet".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::In { with: Some("ChatGPT".into()) })), false), ("Signed in with ChatGPT".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::In { with: None })), true), ("Signed in".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::Out)), false), ("Not signed in. Run this in a terminal, then check again:".to_owned(), true));
        assert_eq!(line(Some(Err("no `codex` on PATH".into())), false), ("Couldn't ask Codex: no `codex` on PATH".to_owned(), true));
        assert_eq!(Client::ALL.map(Client::sign_in_command), ["claude auth login", "codex login"]);
    }
}
