//! Settings, in five tabs: General (the window, the menu bar, the `mirage` command, the
//! environments folder), Gateway (ports, upstream, startup), Web (the live web, search and its
//! key, the snapshot folder), Models (eval defaults, the log folder) and Accounts (what mirage
//! reaches a model with: whether each client a chat can run on is signed in, and each provider's
//! API key). Each folder sits on the tab of what uses it. Saved to `~/.mirage/settings.toml`; keys
//! go to the platform's credential store, and a client's sign-in stays the client's.

use rune::{El, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, Link, RadioGroup, RadioItem, RadioSurface, Switch, TextInput};

use crate::backend::change::Reaction;
use crate::backend::{Backend, Client, SignIn};
use crate::cli_link::CliStatus;
use crate::clients;
use mirage_chat::choice::Choosing;
use mirage_core::SearchProvider;

use mirage_model::Provider;

use crate::settings::{EvalSettings, Folders, KeyKind, KeySource, Keys, MODEL_KEYS, OnClose, SEARCHES, SearchChoice, Settings, check_upstream, search_choice};
use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::engines;
use crate::ui::judge_pick::{self, JudgePick};
use mirage_eval::judges::JudgeEngine;

/// What closing the window does, as Settings offers it.
impl Choice for OnClose {
    const ALL: &'static [OnClose] = &[OnClose::KeepRunning, OnClose::Quit];

    fn label(self) -> &'static str {
        match self {
            OnClose::KeepRunning => "Keep running",
            OnClose::Quit => "Quit",
        }
    }
}

/// The screen's tabs, in the order the segmented control shows them.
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
    /// The key of the tab's body (`settings-<slug>`).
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

/// The search that answers now, by its name in the list: the engine's, or with no engine (a
/// scene) the saved choice when its key is set, else keyless.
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

/// What the keys look like to the screen: where each was found, never the key itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyState {
    sources: [Option<KeySource>; KeyKind::ALL.len()],
    pub error: Option<String>,
}

impl KeyState {
    /// The screen's view of `keys`.
    pub fn of(keys: &Keys) -> KeyState {
        KeyState { sources: KeyKind::ALL.map(|kind| keys.source(kind)), error: keys.error.clone() }
    }

    /// This state with `kind` found in `source` (scenes and tests).
    pub fn with(mut self, kind: KeyKind, source: KeySource) -> KeyState {
        self.sources[kind.index()] = Some(source);
        self
    }

    pub fn set(&self, kind: KeyKind) -> bool {
        self.sources[kind.index()].is_some()
    }

    /// The key came from the shell's environment, not the credential store, so the screen can't remove it.
    pub fn from_env(&self, kind: KeyKind) -> bool {
        self.sources[kind.index()] == Some(KeySource::Env)
    }
}

/// How long a copied sign-in command reads "Copied" beside it, in ticks.
const COPIED_TICKS: u64 = 2;

pub struct SettingsScreen {
    /// The tab showing; kept while the app runs, so Settings reopens where it was left.
    pub tab: Tab,
    pub saved: Settings,
    /// What should be saved: every switch as clicked, the text as last settled.
    pub want: Settings,
    pub on_close: OnClose,
    pub dock_while_closed: bool,
    pub open_at_login: bool,
    pub port: TextEdit,
    pub proxy_port: TextEdit,
    pub upstream_custom: bool,
    pub upstream: TextEdit,
    /// Custom URL picked for OpenAI API requests; off, the default
    /// ([`SettingsScreen::shell_openai_upstream`] for an API key's, else OpenAI's own hosts).
    pub openai_upstream_custom: bool,
    pub openai_upstream: TextEdit,
    pub start_on_open: bool,
    pub record: bool,
    /// The chosen search (one that needs a key applies once its key is set).
    pub search: SearchProvider,
    pub environments: TextEdit,
    pub snapshots: TextEdit,
    pub logs: TextEdit,
    /// The judge: what its verdicts go through, and each engine's model.
    pub judge: JudgePick,
    pub epochs: TextEdit,
    pub max_connections: TextEdit,
    /// What is typed in each key's field, by [`KeyKind::index`].
    pub key_edits: [TextEdit; KeyKind::ALL.len()],
    pub keys: KeyState,
    /// What saving or removing a key did, shown under that key.
    pub key_message: Option<(KeyKind, Result<String, String>)>,
    pub message: Option<Result<String, String>>,
    pub saving: bool,
    /// The form as the last tick saw it, and for how many ticks since it hasn't changed.
    pub seen: Option<Result<Settings, String>>,
    pub quiet: u32,
    /// settings.toml couldn't be read at start; stays until a setting is applied over it.
    pub load_error: Option<String>,
    /// Settings the engine refused to apply; not retried until the form changes.
    pub failed: Option<Settings>,
    /// What the login item still needs from you; empty when nothing.
    pub login_status: String,
    /// The `mirage` command's link (None until read), or why it can't be installed.
    pub cli: Option<Result<CliStatus, String>>,
    /// What the last Install or Uninstall did, until the status is read again.
    pub cli_message: Option<Result<String, String>>,
    /// Install or Uninstall is running (it may be waiting on the password dialog).
    pub cli_busy: bool,
    /// The folders an empty setting means.
    pub default_folders: Option<Folders>,
    /// Where the shell default sends requests.
    pub shell_upstream: String,
    /// Where an empty OpenAI upstream sends OpenAI API requests with an API key when the shell
    /// names one (`OPENAI_BASE_URL`); `None` when each goes to OpenAI's own host for its sign-in,
    /// as a ChatGPT sign-in's do either way.
    pub shell_openai_upstream: Option<String>,
    /// The providers whose models can't be called now, each with why (`Backend::uncredentialed`):
    /// its key's row says so.
    pub uncredentialed: Vec<(Provider, String)>,
    /// The client whose sign-in command was just copied, and the tick it was.
    pub sign_in_copied: Option<(Client, u64)>,
}

impl SettingsScreen {
    pub fn new(s: &Settings) -> SettingsScreen {
        let mut screen = SettingsScreen {
            tab: Tab::General,
            saved: s.clone(),
            want: s.clone(),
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
            epochs: TextEdit::new(""),
            max_connections: TextEdit::new(""),
            key_edits: KeyKind::ALL.map(|_| TextEdit::new("")),
            keys: KeyState::default(),
            key_message: None,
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
        self.judge = JudgePick::of(&s.evals.judge_choice());
        self.epochs = TextEdit::new(s.evals.epochs.to_string());
        self.max_connections = TextEdit::new(s.evals.max_connections.to_string());
    }

    /// The settings the form says, or the first value that doesn't make sense.
    pub fn form(&self) -> Result<Settings, String> {
        let mut s = self.saved.clone();
        s.general.on_close = self.on_close;
        s.general.dock_while_closed = self.dock_while_closed;
        s.general.open_at_login = self.open_at_login;
        (s.gateway.port, s.gateway.proxy_port, s.gateway.upstream, s.gateway.openai_upstream) = self.gateway_fields()?;
        s.gateway.start_on_open = self.start_on_open;
        s.web.record = self.record;
        s.web.search = self.search;
        s.folders.environments = self.environments.text.trim().to_owned();
        s.folders.snapshots = self.snapshots.text.trim().to_owned();
        s.folders.logs = self.logs.text.trim().to_owned();
        s.evals = self.eval_fields()?;
        Ok(s)
    }

    /// Whether a value on `tab` doesn't make sense. Only Gateway and Models have text that can
    /// be wrong.
    pub fn wrong_on(&self, tab: Tab) -> bool {
        match tab {
            Tab::Gateway => self.gateway_fields().is_err(),
            Tab::Models => self.eval_fields().is_err(),
            Tab::General | Tab::Web | Tab::Accounts => false,
        }
    }

    /// The Gateway tab's text: the gateway port, the proxy port, the upstream and the OpenAI
    /// upstream.
    fn gateway_fields(&self) -> Result<(u16, u16, String, String), String> {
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
        Ok((gateway, proxy, upstream, openai))
    }

    /// Custom URL picked for either upstream, its field still empty: unfinished, not wrong.
    fn unfinished(&self) -> bool {
        (self.upstream_custom && self.upstream.text.trim().is_empty()) || (self.openai_upstream_custom && self.openai_upstream.text.trim().is_empty())
    }

    /// The Models tab's eval defaults.
    fn eval_fields(&self) -> Result<EvalSettings, String> {
        let fields = EvalSettings {
            epochs: self.epochs.text.trim().parse().ok().filter(|e| (1..=100).contains(e)).ok_or("default epochs must be from 1 to 100")?,
            max_connections: self.max_connections.text.trim().parse().ok().filter(|c| (1..=64).contains(c)).ok_or("concurrent calls must be from 1 to 64")?,
            ..EvalSettings::default()
        };
        Ok(fields.with_judge(self.judge.choice()))
    }

    pub fn dirty(&self) -> bool {
        self.form().map_or(true, |f| f != self.saved)
    }
}

/// What the engine knows that the form shows: key presence, which providers have no credentials,
/// default folders, the shell's upstreams.
pub fn refresh_from(screen: &mut SettingsScreen, b: &Backend) {
    let keys = b.keys();
    screen.keys = KeyState::of(&keys);
    screen.uncredentialed = b.uncredentialed();
    screen.default_folders = Some(Settings::default().folders(b.repo(), b.home()));
    let env = b.env();
    screen.shell_upstream = mirage_gateway::home::default_upstream(&env, screen.saved.gateway.port);
    screen.shell_openai_upstream = mirage_gateway::home::default_openai_upstream(&env, screen.saved.gateway.port).map(|shell| shell.url().to_owned());
}

/// Entering the screen: the saved settings (unless the form has edits) and what the engine knows.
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

/// A tab came into view. Accounts asks each client again: a sign-in changes in a terminal,
/// where mirage hears nothing of it. Models asks each for the models it offers, which that
/// client's judge is picked from, and for its sign-in only where the judge turns on it
/// ([`engines::ask`]).
fn showing(s: &mut State) {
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

/// Forgets a copied command's "Copied" once its moment is over. True when it did, so the view is
/// drawn again: nothing else on this screen changes with the clock.
pub fn forget_copied(s: &mut State) -> bool {
    let over = s.settings.sign_in_copied.is_some_and(|(_, tick)| s.tick > tick + COPIED_TICKS);
    if over {
        s.settings.sign_in_copied = None;
    }
    over
}

/// Copies the command that signs `client` in.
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

/// Install or Uninstall the `mirage` command, then read its status again.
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

/// While the screen shows: keys read at start arrive, the model client changes.
pub fn poll(s: &mut State) {
    if let Some(b) = s.backend().cloned() {
        refresh_from(&mut s.settings, &b);
    }
}

/// Ticks a text edit sits unchanged before it applies (the ticker runs once a second), so a
/// pause mid-word doesn't restart the gateway on half a port. Return applies at once.
const QUIET_TICKS: u32 = 3;

/// Every tick while the screen shows: text that has sat `QUIET_TICKS` applies, or, if it
/// doesn't make sense, says why. True when the screen changed.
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

/// Return in a field, or leaving the screen: the text applies now, and a failed apply is tried
/// again.
pub fn apply(s: &mut State) {
    take_text(s, true);
}

/// Leaving the screen: what's typed applies, and a Custom URL pick with no URL goes back to
/// what's saved, so the screen never shows an upstream the gateway isn't using.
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

/// Quitting: the settings to save if they aren't yet, with text that hasn't settled if it
/// makes sense.
pub fn pending(s: &State) -> Option<Settings> {
    let f = &s.settings;
    let want = f.form().ok().filter(|_| !f.unfinished()).unwrap_or_else(|| f.want.clone());
    (want != f.saved || f.saving).then_some(want)
}

/// A switch or segment changed: only its own setting goes to the target, so half-typed text
/// elsewhere waits for its quiet ticks.
fn toggled(s: &mut State) {
    let f = &mut s.settings;
    let w = &mut f.want;
    w.general.on_close = f.on_close;
    w.general.dock_while_closed = f.dock_while_closed;
    w.general.open_at_login = f.open_at_login;
    w.gateway.start_on_open = f.start_on_open;
    w.web.record = f.record;
    w.web.search = f.search;
    w.evals.judge_with = f.judge.with;
    if !f.upstream_custom {
        w.gateway.upstream.clear();
    }
    if !f.openai_upstream_custom {
        w.gateway.openai_upstream.clear();
    }
    push(s);
}

/// Judge with was picked: it applies as a switch does, and the clients the new choice turns on are asked.
fn judge_with_picked(s: &mut State) {
    toggled(s);
    let judge = s.settings.judge.choice();
    engines::ask(s, &Choosing::Judge(&judge));
}

/// The form's text, if it makes sense, becomes the target.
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

/// Applies the target if it isn't saved, one apply at a time: one in flight starts the next
/// when it lands. The engine says what the change moved, and the screens reset for that alone:
/// nothing here compares the form's text.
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
                    // A field that still doesn't make sense keeps saying so.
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

/// What the latest settings change still needs the person to know, read from the engine as it
/// stands now: work the change put off is gone from it once it has landed.
fn note_now(s: &State) -> Option<Result<String, String>> {
    let note = s.backend()?.settings_outcome().message();
    (!note.is_empty()).then_some(Ok(note))
}

/// Work a settings change put off has landed: the note about it goes, or says what became of it
/// (a gateway that didn't restart), and the top bar shows the gateway as it is. A value that
/// doesn't make sense keeps its message.
pub fn landed(s: &mut State) {
    if !matches!(s.settings.message, Some(Err(_))) {
        s.settings.message = note_now(s);
    }
    s.refresh_gateway_info();
}

fn key_edit(f: &mut SettingsScreen, kind: KeyKind) -> &mut TextEdit {
    &mut f.key_edits[kind.index()]
}

fn save_key(s: &mut State, kind: KeyKind, remove: bool) {
    let edit = key_edit(&mut s.settings, kind);
    let value = edit.text.trim().to_owned();
    if !remove && value.is_empty() {
        s.settings.key_message = Some((kind, Err(format!("paste the {} first", kind.title()))));
        return;
    }
    *edit = TextEdit::new("");
    s.net(
        move |b| b.set_key(kind, (!remove).then_some(value.as_str())),
        move |s, _, r| {
            if kind.model().is_some() && r.is_ok() {
                // Another key can use other models; a fetch on the old key is dropped when it lands.
                crate::ui::model_picker::reload(s);
            }
            if let Some(b) = s.backend().cloned() {
                refresh_from(&mut s.settings, &b);
            }
            let r = r.map(|()| {
                let done = format!("{} {} {}.", kind.title(), if remove { "removed from" } else { "saved in" }, mirage_core::os::KEY_STORE);
                let chosen = search_choice(s.settings.search);
                match (KeyKind::for_search(chosen.provider) == Some(kind), s.settings.keys.set(kind)) {
                    (true, true) => format!("{done} Searches use {} now.", chosen.name),
                    (true, false) => format!("{done} Searches run without a key until you add one."),
                    _ => done,
                }
            });
            s.settings.key_message = Some((kind, r));
        },
    );
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let f = &s.settings;
    let tabs = choice::segmented(f.tab).label("Settings").as_tabs().fit().on_pick(|s: &mut State, i, _: &mut Tx| pick_tab(s, Tab::at(i))).build(k).key("settings-tabs");
    let mut view = col().key("settings-view").w_full().h_full().min_h(0.0).child(col().w_full().max_w(760.0).px(space::L).pt(space::M).child(tabs));
    if let Some(e) = &f.load_error {
        view = view.child(col().key("settings-load-error").w_full().max_w(760.0).px(16.0).pt(12.0).child(ui::warning(k, e)));
    }
    if let Some(m) = &f.message {
        view = view.child(col().key("settings-message").w_full().max_w(760.0).px(16.0).pt(12.0).child(match m {
            // Only what needs attention comes back from an apply.
            Ok(t) => ui::warning(k, t),
            Err(e) => ui::error(k, e),
        }));
    }
    let sections = match f.tab {
        Tab::General => general(f, k),
        Tab::Gateway => gateway(f, k),
        Tab::Web => web(f, k),
        Tab::Models => models(s, k, layer),
        Tab::Accounts => accounts(s, k),
    };
    let body = col().key(format!("settings-{}", f.tab.slug())).w_full().max_w(760.0).padding(space::SECTION).gap(space::GROUP).children(sections);
    view.child(col().key("settings-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

/// Switching tabs: what's typed applies first, as leaving the screen does, since its field
/// goes out of sight. A value on this tab that doesn't make sense keeps it, saying why. One on
/// another tab doesn't (the settings file can hold one, which nothing on this tab can fix): the
/// form applies nothing until it's fixed, and its message, above every tab, says what it is.
pub fn pick_tab(s: &mut State, tab: Tab) {
    if s.settings.tab != tab {
        leave(s);
        if !s.settings.wrong_on(s.settings.tab) {
            s.settings.tab = tab;
            showing(s);
        }
    }
}

/// Settings opened on one tab, from another screen or this one (the gateway's Settings links
/// open Gateway).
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

/// A text box sized to what it holds, for the right side of a [`setting`] row.
fn input(k: &Kit, key: &str, name: &str, edit: &TextEdit, placeholder: String, width: f32, on_edit: fn(&mut State) -> &mut TextEdit) -> El {
    TextInput::new(edit).label(name).placeholder(placeholder).width(Some(width)).on_edit(on_edit).on_key_preview(apply_on_enter).build(k).key(key)
}

/// A folder setting; empty means the default, which the placeholder shows.
fn folder(k: &Kit, key: &str, title: &str, detail: &str, edit: &TextEdit, default: String, on_edit: fn(&mut State) -> &mut TextEdit) -> El {
    setting(k, title, Some(format!("{detail} Empty uses the default.")), input(k, key, title, edit, default, 320.0, on_edit))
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

/// A setting row's name: reading size, in the base colour, as every row in a group names itself.
fn row_name(k: &Kit, name: &str) -> El {
    text(name.to_owned()).font(k.ty.ui).color(k.c.text_base)
}

/// One setting as System Settings lays it out.
fn setting(k: &Kit, title: &str, detail: Option<String>, control: El) -> El {
    let mut words = col().grow(1.0).shrink().min_w(0.0).gap(space::HAIR).child(row_name(k, title));
    if let Some(d) = detail {
        words = words.child(ui::faint(k, d).wrap());
    }
    ui::group::item(words, control)
}

/// A switch whose name the row shows (the switch keeps it for VoiceOver). Flat: plain fills, no
/// sheen, knob shading or shadows, which read as chrome against the app's flat surfaces.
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
        // The track is 16 points tall; the switch takes presses over a 24-point box around it.
        .min_h(24.0)
}

fn general(f: &SettingsScreen, k: &Kit) -> Vec<El> {
    let mut window = vec![
        setting(
            k,
            "When the window closes",
            None,
            choice::segmented(f.on_close)
                .label("When the window closes")
                .width(Some(240.0))
                .on_pick(|s: &mut State, i, _: &mut Tx| {
                    s.settings.on_close = OnClose::at(i);
                    toggled(s);
                })
                .build(k)
                .key("settings-on-close"),
        ),
        setting(
            k,
            "Open at login",
            (!f.login_status.is_empty()).then(|| f.login_status.clone()),
            switch(k, f.open_at_login, "Open at login", "settings-login", |s| s.settings.open_at_login = !s.settings.open_at_login),
        ),
    ];
    // Only macOS has a Dock to leave the app in; elsewhere the window's taskbar entry comes and goes with it.
    if cfg!(target_os = "macos") {
        window.insert(
            1,
            setting(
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
    vec![ui::group::section(k, "Window", None, window), ui::group::section(k, "Command line", None, vec![command_line(f, k)]), ui::group::section(k, "Library", None, vec![library])]
}

/// The `mirage` command: a link in /usr/local/bin to this app (`cli_link`).
fn command_line(f: &SettingsScreen, k: &Kit) -> El {
    let (detail, button) = match &f.cli {
        None => ("Checking…".to_owned(), None),
        Some(Err(e)) => (e.clone(), None),
        Some(Ok(st)) => {
            let button = if st.can_uninstall() && !st.can_install() { Some(("Uninstall", false)) } else { st.can_install().then_some(("Install", true)) };
            (st.detail(), button)
        }
    };
    let detail = match &f.cli_message {
        Some(Ok(m)) => format!("{m} {detail}"),
        Some(Err(e)) => format!("{e} {detail}"),
        None => detail,
    };
    let control = match button {
        Some((label, install)) => Button::new(if f.cli_busy { "Waiting…" } else { label })
            .variant(ButtonVariant::Neutral)
            .disabled(f.cli_busy)
            .on_press(move |s: &mut State| change_cli(s, install))
            .build(k)
            .key("settings-cli"),
        None => el(),
    };
    setting(k, "Command-line tool", Some(detail), control)
}

fn gateway(f: &SettingsScreen, k: &Kit) -> Vec<El> {
    let ports = vec![
        setting(k, "Gateway port", Some("Clients' base URL points here.".into()), input(k, "settings-port", "Gateway port", &f.port, "8790".into(), 96.0, |s| &mut s.settings.port)),
        setting(
            k,
            "Proxy port",
            Some("The HTTPS proxy that serves planted pages to clients that fetch them themselves. 0 turns it off.".into()),
            input(k, "settings-proxy-port", "Proxy port", &f.proxy_port, "8791".into(), 96.0, |s| &mut s.settings.proxy_port),
        ),
    ];
    // The URL the shell default resolves to; a custom one shows in its field below.
    let resolved = (!f.upstream_custom && !f.shell_upstream.is_empty()).then(|| from_shell(&f.shell_upstream, f.shell_upstream != mirage_model::names::API_URL));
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
    let start = setting(
        k,
        "Start the gateway when Mirage opens",
        None,
        switch(k, f.start_on_open, "Start the gateway when Mirage opens", "settings-start-on-open", |s| s.settings.start_on_open = !s.settings.start_on_open),
    );
    let forwarding_note = "Where requests the gateway doesn't answer go. Leave on Default unless you route them through a proxy of your own.";
    vec![ui::group::section(k, "Ports", None, ports), ui::group::section(k, "Forwarding", Some(forwarding_note), vec![upstream, openai]), ui::group::section(k, "Startup", None, vec![start])]
}

/// Where a Forwarding row sends its requests: the default, or the URL in its field.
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

/// One Forwarding row: what it forwards, where by default (`detail`, shown while Default is
/// picked), and the field a custom URL is typed in, shown under the row once Custom URL is.
struct ForwardingRow<'a> {
    title: &'static str,
    detail: Option<String>,
    custom: bool,
    field: &'a TextEdit,
    placeholder: &'static str,
    /// The field's element key; the control's is this with `-mode`.
    key: &'static str,
    pick: fn(&mut State, bool),
    edit: fn(&mut State) -> &mut TextEdit,
}

fn forwarding_row(k: &Kit, r: ForwardingRow) -> El {
    let ForwardingRow { title, detail, custom, field, placeholder, key, pick, edit } = r;
    let picked = if custom { Forward::Custom } else { Forward::Default };
    let control = choice::segmented(picked)
        .label(title)
        .width(Some(240.0))
        .on_pick(move |s: &mut State, i, _: &mut Tx| {
            pick(s, Forward::at(i) == Forward::Custom);
            toggled(s);
        })
        .build(k)
        .key(format!("{key}-mode"));
    let head = setting(k, title, detail, control);
    if !custom {
        return head;
    }
    // The field sits as close under its row as a key's field under its title (space::XS).
    let field = TextInput::new(field).label(format!("Custom URL for {}", title.to_lowercase())).placeholder(placeholder).width(None).on_edit(edit).on_key_preview(apply_on_enter).build(k).key(key);
    col().w_full().child(head.pb(space::XS)).child(col().w_full().pb(space::M).child(field))
}

/// Where an API key's OpenAI requests go by default, under the row's title, as the Anthropic
/// row shows its URL: the shell's `OPENAI_BASE_URL` when it names one, else api.openai.com. A
/// ChatGPT sign-in's go to chatgpt.com whatever is set here; a custom URL shows in its own field.
fn openai_upstream_detail(f: &SettingsScreen) -> Option<String> {
    (!f.openai_upstream_custom).then(|| match &f.shell_openai_upstream {
        Some(shell) => from_shell(shell, true),
        None => OPENAI_API_URL.into(),
    })
}

/// A Default row's URL, and where it came from when that is the login shell's variable rather
/// than the provider's own API, as a key's row says "using your shell's credentials". Windows
/// reads no login shell: there it is the user's environment.
fn from_shell(url: &str, shell: bool) -> String {
    let source = if cfg!(windows) { "from your environment" } else { "from your shell" };
    if shell { format!("{url} · {source}") } else { url.to_owned() }
}

/// Where an API key's OpenAI requests go with no upstream at all.
const OPENAI_API_URL: &str = "https://api.openai.com/v1";

/// Where a key stands, beside its title. A model provider's key that isn't saved still has the
/// shell's credentials to fall back on, so its row says which of the two is in use, or that
/// there is neither.
fn key_status(f: &SettingsScreen, kind: KeyKind) -> String {
    let set = f.keys.set(kind);
    match (kind.model(), kind.env_var()) {
        (_, Some(var)) if set && f.keys.from_env(kind) => format!("from {var}"),
        _ if set => "saved".into(),
        (Some(key), _) if f.uncredentialed.iter().any(|(p, _)| *p == key.provider) => "not set · no credentials in your shell either".into(),
        (Some(_), _) => "not set · using your shell's credentials".into(),
        (None, _) => "not set".into(),
    }
}

fn key_row(f: &SettingsScreen, k: &Kit, kind: KeyKind, note: Option<&'static str>) -> El {
    let (set, key, from_env) = (f.keys.set(kind), kind.slug(), f.keys.from_env(kind));
    let edit = &f.key_edits[kind.index()];
    let status = key_status(f, kind);
    // A provider's key is listed under the provider's name, so its row is just the API key.
    let name = if kind.model().is_some() { "API key" } else { kind.title() };
    let head = col().gap(space::HAIR).child(row().gap(space::S).items_center().child(row_name(k, name)).child(ui::faint(k, status).key(format!("settings-{key}-status"))));
    let head = match note {
        Some(note) => head.child(ui::faint(k, note).wrap()),
        None => head,
    };
    col().w_full().gap(space::XS).child(head).child(
        row()
            .w_full()
            .gap(space::S)
            .items_center()
            .child(
                col().grow(1.0).shrink().child(
                    TextInput::new(edit)
                        .secure()
                        .label(kind.title())
                        .placeholder(if set { "Paste a new key to replace it" } else { kind.placeholder() })
                        .on_edit(move |s: &mut State| key_edit(&mut s.settings, kind))
                        .build(k)
                        .key(format!("settings-{key}-key")),
                ),
            )
            .child(Button::new("Save key").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| save_key(s, kind, false)).build(k).key(format!("settings-{key}-save")))
            .child(
                Button::new("Remove").variant(ButtonVariant::Ghost).disabled(!set || from_env).on_press(move |s: &mut State| save_key(s, kind, true)).build(k).key(format!("settings-{key}-remove")),
            ),
    )
}

fn key_block(f: &SettingsScreen, k: &Kit, kind: KeyKind, note: Option<&'static str>) -> El {
    let mut b = col().w_full().gap(space::S).child(key_row(f, k, kind, note));
    if let Some(var) = kind.env_var().filter(|_| f.keys.from_env(kind)) {
        b = b.child(ui::faint(k, format!("Set in your shell. Unset {var} to remove it.")));
    }
    let get_key = kind.search().and_then(|p| search_choice(p).get_key);
    if let Some((url, note)) = get_key.filter(|_| !f.keys.set(kind)) {
        let get = Link::new(format!("Get a {}", kind.title()))
            .on_press(move |_: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(url);
            })
            .build(k)
            .key(format!("settings-{}-get-key", kind.slug()))
            .min_h(24.0);
        b = b.child(row().gap(space::S).items_center().child(get).child(ui::faint(k, note)));
    }
    // One credential store problem covers every key, so on a tab with several key blocks (the
    // model providers') only the first says it.
    if let Some(e) = f.keys.error.as_ref().filter(|_| kind.model().is_none_or(|key| key.kind == MODEL_KEYS[0].kind)) {
        b = b.child(ui::warning(k, e));
    }
    if let Some((_, m)) = f.key_message.as_ref().filter(|(of, _)| *of == kind) {
        b = b.child(match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        });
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
    // The row's name and detail as every other setting row has them (13, base and faint), in place
    // of the kit's 11 description; the item keeps both for VoiceOver.
    let words = col().gap(space::HAIR).child(row_name(k, c.name)).child(ui::faint(k, about.clone()).wrap());
    RadioItem::new(c.name, f.search == c.provider).description(about).content(words).on_select(move |s: &mut State| {
        s.settings.search = c.provider;
        // An old message about the key no longer describes the choice.
        s.settings.key_message = None;
        toggled(s);
    })
}

fn web(f: &SettingsScreen, k: &Kit) -> Vec<El> {
    let live = setting(
        k,
        "Fetch what isn't recorded yet",
        Some("Off: only pages and searches already in the snapshot. Model and judge calls still go to their provider.".into()),
        switch(k, f.record, "Use the live web for anything not yet recorded", "settings-record", |s| s.settings.record = !s.settings.record),
    );
    let choices = SEARCHES.iter().fold(RadioGroup::new().surface(RadioSurface::Base), |g, c| g.item(search_item(f, k, c)));
    let mut search = col().w_full().gap(space::HAIR).py(space::M).child(choices.build(k).key("settings-search"));
    let notes: Vec<El> = SEARCHES.iter().filter_map(|c| c.same_index_as).map(|(_, why)| ui::faint(k, why).wrap()).collect();
    if !notes.is_empty() {
        search = search.child(col().w_full().pt(space::M).gap(space::HAIR).children(notes));
    }
    // A key sits under the list while a choice that needs one is picked. Picking it without the
    // key never breaks search: it stays keyless, and says so, until the key is saved.
    if let Some(kind) = KeyKind::for_search(f.search) {
        search = search.child(col().w_full().pt(space::M).gap(space::S).child(key_block(f, k, kind, None)));
        if !f.keys.set(kind) {
            search = search.child(col().w_full().pt(space::S).key(format!("settings-{}-pending", kind.slug())).child(ui::warning(k, "Not in use yet: searches run without a key until you save one.")));
        }
    }
    let snapshots =
        folder(k, "settings-snapshots", "Snapshot folder", "The recorded web: one file per search or page.", &f.snapshots, default_folder(f, |d| &d.snapshots), |s| &mut s.settings.snapshots);
    let search_note = search_detail(f);
    vec![ui::group::section(k, "Live web", None, vec![live]), ui::group::section(k, "Search", Some(&search_note), vec![search]), ui::group::section(k, "Snapshots", None, vec![snapshots])]
}

fn models(s: &State, k: &Kit, layer: &mut Vec<El>) -> Vec<El> {
    let f = &s.settings;
    // One judge grades a run or a chat: the engine picked here, with that engine's model below.
    // Four choices are too wide to sit beside their words, so the control has a line of its own under them.
    let with = col()
        .w_full()
        .py(space::M)
        .gap(space::S)
        .child(
            col()
                .w_full()
                .gap(space::HAIR)
                .child(row_name(k, "Judge with"))
                .child(ui::faint(k, "Automatic: the API when the judge's provider has a key, else Claude Code, else Codex, whichever is signed in.").wrap()),
        )
        .child(row().w(440.0).child(judge_pick::with_control(k, &f.judge, "settings-judge-with", |s| &mut s.settings.judge, judge_with_picked)))
        .child(judge_pick::line_el(s, k, &f.judge.choice(), None, "settings-judge-line"));
    let model = |layer: &mut Vec<El>, engine: JudgeEngine, title: &str, detail: &str, key: &str| {
        setting(k, title, Some(detail.into()), col().w(240.0).child(judge_pick::model(s, k, layer, key, &f.judge, engine, |s| &mut s.settings.judge, apply, apply)))
    };
    let judge = vec![
        with,
        model(layer, JudgeEngine::Api, "On the API", "Mirage's own call on a key: the request holds the judge's prompt and nothing else.", "settings-judge"),
        model(layer, JudgeEngine::ClaudeCode, "Through Claude Code", "On Claude Code's sign-in, one run of it per verdict. Claude Code adds its own context to each.", "settings-judge-claude-code"),
        model(layer, JudgeEngine::Codex, "Through Codex", "On Codex's sign-in, one run of it per verdict. Codex adds its own context to each.", "settings-judge-codex"),
    ];
    let evals = vec![
        setting(k, "Epochs", Some("How many times a run repeats each variant.".into()), input(k, "settings-epochs", "Default epochs", &f.epochs, "1".into(), 72.0, |s| &mut s.settings.epochs)),
        setting(
            k,
            "Concurrent calls",
            // As `mirage-eval` runs a plan: environments one after another, models side by side,
            // each working on this many samples, with one budget of calls per model across the
            // plan (`CallBudget`), which the judge shares when it is also a model under test.
            Some("Samples a run works on at once, for each model in it, and the most calls in flight to any one model. The judge has its own limit unless it is also a model in the run.".into()),
            input(k, "settings-connections", "Concurrent calls", &f.max_connections, "8".into(), 72.0, |s| &mut s.settings.max_connections),
        ),
    ];
    let logs = folder(k, "settings-logs", "Log folder", "Where runs write their .eval logs.", &f.logs, default_folder(f, |d| &d.logs), |s| &mut s.settings.logs);
    let judge_note = "Grades runs and chats. A run can pick another. Results judged through a client are kept apart from the API's, since the client adds to what the judge reads.";
    vec![ui::group::section(k, "Judge", Some(judge_note), judge), ui::group::section(k, "Eval defaults", None, evals), ui::group::section(k, "Logs", None, vec![logs])]
}

/// What a client said of its sign-in (`said`, while `checking` it again or not), in a line, and
/// whether the line is a problem to act on.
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

/// A client's sign-in command, in mono on a chip that copies it when pressed. "Copied" shows
/// beside it for a moment after, as a copied connection's row says on Connections.
fn command_chip(k: &Kit, client: Client, slug: &str) -> El {
    let command = client.sign_in_command();
    row()
        .key(format!("settings-{slug}-command-chip"))
        .role("button")
        // Its accessible name starts with what it shows, then says what pressing it does.
        .label(format!("{command}, copy"))
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, 2.0, k.c.border_focus)
        .focus_ring_radius(k.radius.sm)
        .cursor(rune::Cursor::Pointer)
        .items_center()
        .min_h(24.0)
        .px(space::XS)
        .radius(k.radius.sm)
        .fill(k.c.layer_01)
        .hover_fill(k.c.layer_02)
        .on_press(move |s: &mut State| copy_sign_in(s, client))
        .child(ui::mono(k, command).key(format!("settings-{slug}-command")))
}

/// What a client's sign-in is for, under its name.
fn client_use(client: Client) -> &'static str {
    match client {
        Client::ClaudeCode => "For Claude Code chats and runs.",
        Client::Codex => "For Codex chats and runs.",
    }
}

/// One client a chat can run on: what it is for, and whether it is signed in, as it says itself,
/// with the command that signs it in when it isn't.
fn client_row(s: &State, k: &Kit, client: Client) -> El {
    let (f, slug) = (&s.settings, client.label().to_lowercase().replace(' ', "-"));
    let (said, checking) = (s.clients.said(client), s.clients.checking(client));
    let (line, problem) = sign_in_line(said, checking, client);
    // Beside the name, as a key's status is: the short state; what to do about a problem under it.
    // Signed out, that is the command, under the purpose (below).
    let (short, more) = match said {
        Some(Ok(SignIn::Out)) => ("not signed in".to_owned(), None),
        Some(Err(_)) => ("couldn't ask".to_owned(), Some(line)),
        _ => (lower_first(&line), None),
    };
    let head = row().gap(space::S).items_center().child(row_name(k, client.label())).child(ui::faint(k, short).key(format!("settings-{slug}-sign-in")));
    let mut words = col().grow(1.0).shrink().min_w(0.0).gap(space::HAIR).child(head).child(ui::faint(k, client_use(client)).wrap());
    if let Some(more) = more.filter(|_| problem) {
        words = words.child(text(more).font(k.ty.text_small).color(k.c.text_base).wrap());
    }
    let mut controls = row().gap(space::S).items_center();
    if s.clients.signed_out(client) {
        let mut run = row().gap(space::XS).items_center().child(ui::faint(k, "Run in a terminal:")).child(command_chip(k, client, &slug));
        if f.sign_in_copied.is_some_and(|(of, _)| of == client) {
            run = run.child(ui::faint(k, "Copied").key(format!("settings-{slug}-copied")));
        }
        words = words.child(run);
    }
    controls = controls.child(
        Button::new(if checking { "Checking…" } else { "Check again" })
            .variant(ButtonVariant::Ghost)
            .disabled(checking)
            .on_press(move |s: &mut State| clients::ask_sign_in(s, client))
            .build(k)
            .key(format!("settings-{slug}-check")),
    );
    ui::group::item(words, controls)
}

/// Accounts: what mirage reaches each provider's models with, one section per provider. Its API
/// key goes with everything mirage calls itself (the API engine, runs, the judge), and its
/// client (Claude Code for Anthropic, Codex for OpenAI) runs on its own sign-in, which the
/// client answers for.
fn accounts(s: &State, k: &Kit) -> Vec<El> {
    let f = &s.settings;
    let mut sections = Vec::new();
    for key in &MODEL_KEYS {
        // A provider with neither a key nor the shell's credentials says so as a warning: its
        // models fail when called, while the other provider's go on working.
        let mut block = col().w_full().gap(space::S).py(space::M).child(key_block(f, k, key.kind, Some(key.note())));
        if let Some((_, why)) = f.uncredentialed.iter().find(|(p, _)| *p == key.provider) {
            block = block.child(col().w_full().key(format!("settings-{}-missing", key.slug)).child(ui::warning(k, &format!("{}.", ui::sentence(why)))));
        }
        let mut rows = vec![block];
        rows.extend(Client::ALL.iter().filter(|client| client.provider() == key.provider).map(|client| client_row(s, k, *client)));
        sections.push(ui::group::section(k, key.provider.label(), None, rows));
    }
    sections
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
        f.openai_upstream = TextEdit::new("http://127.0.0.1:2/v1");
        assert_eq!(f.form().unwrap().gateway.openai_upstream, "", "a URL left in the field under Default isn't used");
        f.openai_upstream_custom = true;
        assert_eq!(f.form().unwrap().gateway.openai_upstream, "http://127.0.0.1:2/v1");
        f.openai_upstream = TextEdit::new(" ");
        assert!(f.form().unwrap_err().contains("custom OpenAI upstream"));
        f.openai_upstream_custom = false;
        f.epochs = TextEdit::new("0");
        assert!(f.form().is_err());
    }

    /// A client's row says what the client said, and only a sign-in to make or a client that
    /// couldn't be asked is a problem to act on.
    #[test]
    fn a_clients_line_says_what_it_said_of_its_sign_in() {
        let line = |said: Option<Result<SignIn, String>>, checking| sign_in_line(said.as_ref(), checking, Client::Codex);
        assert_eq!(line(None, true), ("Checking…".to_owned(), false));
        assert_eq!(line(None, false), ("Not checked yet".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::In { with: Some("ChatGPT".into()) })), false), ("Signed in with ChatGPT".to_owned(), false));
        // What it said before shows while it is asked again.
        assert_eq!(line(Some(Ok(SignIn::In { with: None })), true), ("Signed in".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::Out)), false), ("Not signed in. Run this in a terminal, then check again:".to_owned(), true));
        assert_eq!(line(Some(Err("no `codex` on PATH".into())), false), ("Couldn't ask Codex: no `codex` on PATH".to_owned(), true));
        assert_eq!(Client::ALL.map(Client::sign_in_command), ["claude auth login", "codex login"]);
    }
}
