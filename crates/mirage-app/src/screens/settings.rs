//! Settings, in five tabs: General (the window, the menu bar, the `mirage` command, the
//! environments folder), Gateway (ports, upstream, startup), Web (the live web, search and its
//! key, the snapshot folder), Models (eval defaults, the log folder) and Accounts (what mirage
//! reaches a model with: whether each client a chat can run on is signed in, and each provider's
//! API key). Each folder sits on the tab of what uses it. Saved to `~/.mirage/settings.toml`; keys
//! go to the platform's credential store, and a client's sign-in stays the client's.

use rune::{El, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, Link, RadioGroup, RadioItem, RadioSurface, SegmentedControl, Switch, TextInput};

use crate::backend::change::Reaction;
use crate::backend::{Backend, ChatClient, SignIn};
use crate::cli_link::CliStatus;
use mirage_core::SearchProvider;

use mirage_model::Provider;

use crate::settings::{EvalSettings, Folders, KeyKind, KeySource, Keys, MODEL_KEYS, OnClose, SEARCHES, SearchChoice, Settings, check_upstream, search_choice};
use crate::state::State;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::judge_pick::{self, JudgePick};
use crate::ui::model_picker;
use mirage_eval::judges::JudgeEngine;

const UPSTREAM: [&str; 2] = ["Shell default", "Custom URL"];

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

/// What a client said of its sign-in, as Accounts shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientSignIn {
    /// `None` until the client has answered; `Err` is why it couldn't say (not installed, too
    /// old to be asked).
    pub status: Option<Result<SignIn, String>>,
    /// The client is being asked now.
    pub checking: bool,
    /// It was asked again while being asked: the answer on its way may be from before whatever
    /// prompted that (the login shell's environment arriving, a sign-in just made), so it is
    /// asked once more when that answer lands.
    pub again: bool,
}

impl ClientSignIn {
    /// The client said it isn't signed in: a chat on it would fail.
    pub fn signed_out(&self) -> bool {
        self.status == Some(Ok(SignIn::Out))
    }
}

/// The command that signs `client` in, for a person to run in a terminal: a sign-in opens a
/// browser and may ask for a code, which a client does in a terminal of its own.
pub fn sign_in_command(client: ChatClient) -> &'static str {
    match client {
        ChatClient::ClaudeCode => mirage_chat::claude_code::SIGN_IN,
        ChatClient::Codex => mirage_chat::codex::SIGN_IN,
    }
}

/// How long a Copy button reads "Copied", in ticks.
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
    /// The OpenAI upstream; empty means the default ([`SettingsScreen::shell_openai_upstream`],
    /// else OpenAI's own hosts).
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
    /// Each client's sign-in, in [`ChatClient::ALL`]'s order.
    pub sign_ins: [ClientSignIn; ChatClient::ALL.len()],
    /// The client whose sign-in command was just copied, and the tick it was.
    pub sign_in_copied: Option<(ChatClient, u64)>,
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
            sign_ins: Default::default(),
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

    /// What `client` said of its sign-in.
    pub fn sign_in(&self, client: ChatClient) -> &ClientSignIn {
        &self.sign_ins[ChatClient::ALL.iter().position(|c| *c == client).unwrap_or_default()]
    }

    pub fn sign_in_mut(&mut self, client: ChatClient) -> &mut ClientSignIn {
        &mut self.sign_ins[ChatClient::ALL.iter().position(|c| *c == client).unwrap_or_default()]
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
        let upstream = if self.upstream_custom { self.upstream.text.trim().trim_end_matches('/').to_owned() } else { String::new() };
        if self.upstream_custom && upstream.is_empty() {
            return Err("give the custom upstream's URL, or pick Shell default".into());
        }
        check_upstream("upstream", &upstream)?;
        let openai = self.openai_upstream.text.trim().trim_end_matches('/').to_owned();
        check_upstream("OpenAI upstream", &openai)?;
        Ok((gateway, proxy, upstream, openai))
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
/// ([`judge_pick::ask`]).
fn showing(s: &mut State) {
    if s.settings.tab == Tab::Accounts {
        check_sign_ins(s);
    }
    if s.settings.tab == Tab::Models {
        let judge = s.settings.judge.choice();
        judge_pick::ask(s, &judge);
        for client in ChatClient::ALL {
            if s.models.client(client).list.is_none() || s.models.client(client).failed() {
                model_picker::load_client(s, client);
            }
        }
    }
}

/// Asks every client whether it is signed in.
pub fn check_sign_ins(s: &mut State) {
    for client in ChatClient::ALL {
        check_sign_in(s, client);
    }
}

/// Asks `client` whether it is signed in, one asking at a time: each runs the client's
/// program, which one that hangs holds for its whole wait. Asked while it is being asked, it is
/// asked once more when that answer lands, since that answer may be from before the reason for
/// asking again. What it said before shows until it answers.
pub fn check_sign_in(s: &mut State, client: ChatClient) {
    if s.bridge.is_none() {
        return;
    }
    let asked = s.settings.sign_in_mut(client);
    if asked.checking {
        asked.again = true;
        return;
    }
    asked.checking = true;
    s.net(
        move |b| b.client_sign_in(client),
        move |s, _, r| {
            let again = std::mem::take(&mut s.settings.sign_in_mut(client).again);
            *s.settings.sign_in_mut(client) = ClientSignIn { status: Some(r), checking: false, again: false };
            if again {
                check_sign_in(s, client);
            }
        },
    );
}

/// Forgets a Copy button's "Copied" once its moment is over. True when it did, so the view is
/// drawn again: nothing else on this screen changes with the clock.
pub fn forget_copied(s: &mut State) -> bool {
    let over = s.settings.sign_in_copied.is_some_and(|(_, tick)| s.tick > tick + COPIED_TICKS);
    if over {
        s.settings.sign_in_copied = None;
    }
    over
}

/// Copies the command that signs `client` in.
fn copy_sign_in(s: &mut State, client: ChatClient) {
    // Scenes and tests have no engine, and leave the clipboard alone.
    if s.bridge.is_some() {
        crate::tray::copy(sign_in_command(client));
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
    apply(s);
}

/// Quitting: the settings to save if they aren't yet, with text that hasn't settled if it
/// makes sense.
pub fn pending(s: &State) -> Option<Settings> {
    let f = &s.settings;
    let unfinished = f.upstream_custom && f.upstream.text.trim().is_empty();
    let want = f.form().ok().filter(|_| !unfinished).unwrap_or_else(|| f.want.clone());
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
    push(s);
}

/// Judge with was picked: it applies as a switch does, and the clients the new choice turns on are asked.
fn judge_with_picked(s: &mut State) {
    toggled(s);
    let judge = s.settings.judge.choice();
    judge_pick::ask(s, &judge);
}

/// The form's text, if it makes sense, becomes the target.
fn take_text(s: &mut State, retry: bool) {
    let f = &mut s.settings;
    // Custom URL just picked, its field still empty: unfinished, not wrong.
    let unfinished = f.upstream_custom && f.upstream.text.trim().is_empty();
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
    let mut view = col().key("settings-view").w_full().h_full().min_h(0.0).child(col().w_full().max_w(760.0).px(16.0).pt(14.0).child(tabs));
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
    let body = col().key(format!("settings-{}", f.tab.slug())).w_full().max_w(760.0).padding(16.0).gap(22.0).children(sections);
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

/// A titled group as System Settings draws one: the title above a card of rows split by rules.
fn section(k: &Kit, title: &str, note: Option<&str>, rows: Vec<El>) -> El {
    let mut card = col().w_full().px(12.0).py(2.0).radius(k.radius.md).fill(k.c.bg_base).border(1.0, k.c.border_weak);
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(rule(k));
        }
        card = card.child(r);
    }
    let mut head = col().w_full().gap(2.0).child(ui::title(k, title));
    if let Some(n) = note {
        head = head.child(text(n.to_owned()).font(k.ty.text_small).color(k.c.text_faint).wrap());
    }
    col().w_full().gap(8.0).child(head).child(card)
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

/// One setting as System Settings lays it out.
fn setting(k: &Kit, title: &str, detail: Option<String>, control: El) -> El {
    let mut words = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(text(title.to_owned()).font(k.ty.ui).color(k.c.text_base));
    if let Some(d) = detail {
        words = words.child(text(d).font(k.ty.text_small).color(k.c.text_faint).wrap());
    }
    row().w_full().gap(16.0).items_center().py(10.0).child(words).child(control)
}

fn rule(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_weak)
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
    vec![section(k, "Window", None, window), section(k, "Command line", None, vec![command_line(f, k)]), section(k, "Library", None, vec![library])]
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
    let resolved = (!f.upstream_custom && !f.shell_upstream.is_empty()).then(|| f.shell_upstream.clone());
    let mut upstream = col().w_full().child(setting(
        k,
        "Send Anthropic API requests on to",
        resolved,
        SegmentedControl::new(&UPSTREAM, Some(usize::from(f.upstream_custom)))
            .label("Upstream")
            .width(Some(240.0))
            .on_pick(|s: &mut State, i, _: &mut Tx| {
                s.settings.upstream_custom = i == 1;
                toggled(s);
            })
            .build(k)
            .key("settings-upstream-mode"),
    ));
    if f.upstream_custom {
        upstream = upstream.child(
            col().w_full().pb(10.0).child(
                TextInput::new(&f.upstream)
                    .label("Custom upstream")
                    .placeholder("https://api.anthropic.com")
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.settings.upstream)
                    .on_key_preview(apply_on_enter)
                    .build(k)
                    .key("settings-upstream"),
            ),
        );
    }
    let openai = setting(
        k,
        "Send OpenAI API requests on to",
        Some(openai_upstream_detail(f)),
        input(k, "settings-openai-upstream", "OpenAI upstream", &f.openai_upstream, OPENAI_UPSTREAM_EXAMPLE.into(), 240.0, |s| &mut s.settings.openai_upstream),
    );
    let start = setting(
        k,
        "Start the gateway when Mirage opens",
        None,
        switch(k, f.start_on_open, "Start the gateway when Mirage opens", "settings-start-on-open", |s| s.settings.start_on_open = !s.settings.start_on_open),
    );
    let upstream_note = "Where the gateway sends what it doesn't answer itself: Anthropic API requests to the first, and OpenAI API requests (Codex's among them) to the second.";
    vec![section(k, "Ports", None, ports), section(k, "Upstream", Some(upstream_note), vec![upstream, openai]), section(k, "Startup", None, vec![start])]
}

/// What the OpenAI upstream's field shows while it is empty: the form a URL there takes.
const OPENAI_UPSTREAM_EXAMPLE: &str = "https://api.openai.com/v1";

/// What the OpenAI upstream's field means now, under it. A URL there takes every OpenAI request.
/// Empty, a ChatGPT sign-in's go to chatgpt.com whatever the shell says, and an API key's to the
/// shell's `OPENAI_BASE_URL` when it names one, else to api.openai.com.
fn openai_upstream_detail(f: &SettingsScreen) -> String {
    let form = "A base URL ending /v1.";
    match &f.shell_openai_upstream {
        _ if !f.openai_upstream.text.trim().is_empty() => format!("{form} Every OpenAI request goes here, a ChatGPT sign-in's too. Empty uses the default."),
        Some(shell) => format!("{form} Empty sends an API key's requests to your shell's OPENAI_BASE_URL, now {shell}, and a ChatGPT sign-in's to chatgpt.com."),
        None => format!("{form} Empty uses OpenAI's own hosts: chatgpt.com for a ChatGPT sign-in, api.openai.com for an API key."),
    }
}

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

fn key_row(f: &SettingsScreen, k: &Kit, kind: KeyKind) -> El {
    let (set, key, from_env) = (f.keys.set(kind), kind.slug(), f.keys.from_env(kind));
    let edit = &f.key_edits[kind.index()];
    let status = key_status(f, kind);
    col().w_full().gap(4.0).child(row().gap(8.0).items_center().child(ui::label(k, kind.title())).child(ui::faint(k, status).key(format!("settings-{key}-status")))).child(
        row()
            .w_full()
            .gap(8.0)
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

fn key_block(f: &SettingsScreen, k: &Kit, kind: KeyKind) -> El {
    let mut b = col().w_full().gap(8.0).child(key_row(f, k, kind));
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
        b = b.child(row().gap(6.0).items_center().child(get).child(ui::faint(k, note)));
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

fn search_item(f: &SettingsScreen, c: &'static SearchChoice) -> RadioItem {
    let mut about = c.setup.to_owned();
    if let Some((who, _)) = c.same_index_as {
        about.push_str(&format!(" Same index as {who}."));
    }
    RadioItem::new(c.name, f.search == c.provider).description(about).on_select(move |s: &mut State| {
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
    let choices = SEARCHES.iter().fold(RadioGroup::new().surface(RadioSurface::Base), |g, c| g.item(search_item(f, c)));
    let mut search = col().w_full().gap(2.0).py(10.0).child(choices.build(k).key("settings-search"));
    let notes: Vec<El> = SEARCHES.iter().filter_map(|c| c.same_index_as).map(|(_, why)| text(why).font(k.ty.text_small).color(k.c.text_faint).wrap()).collect();
    if !notes.is_empty() {
        search = search.child(col().w_full().pt(10.0).gap(2.0).children(notes));
    }
    // A key sits under the list while a choice that needs one is picked. Picking it without the
    // key never breaks search: it stays keyless, and says so, until the key is saved.
    if let Some(kind) = KeyKind::for_search(f.search) {
        search = search.child(col().w_full().pt(10.0).gap(8.0).child(key_block(f, k, kind)));
        if !f.keys.set(kind) {
            search = search.child(col().w_full().pt(8.0).key(format!("settings-{}-pending", kind.slug())).child(ui::warning(k, "Not in use yet: searches run without a key until you save one.")));
        }
    }
    let snapshots =
        folder(k, "settings-snapshots", "Snapshot folder", "The recorded web: one file per search or page.", &f.snapshots, default_folder(f, |d| &d.snapshots), |s| &mut s.settings.snapshots);
    let search_note = search_detail(f);
    vec![section(k, "Live web", None, vec![live]), section(k, "Search", Some(&search_note), vec![search]), section(k, "Snapshots", None, vec![snapshots])]
}

fn models(s: &State, k: &Kit, layer: &mut Vec<El>) -> Vec<El> {
    let f = &s.settings;
    // One judge grades a run or a chat: the engine picked here, with that engine's model below.
    // Four choices are too wide to sit beside their words, so the control has a line of its own under them.
    let with = col()
        .w_full()
        .py(10.0)
        .gap(8.0)
        .child(
            col()
                .w_full()
                .gap(2.0)
                .child(text("Judge with").font(k.ty.ui).color(k.c.text_base))
                .child(text("Automatic: the API when the judge's provider has a key, else Claude Code, else Codex, whichever is signed in.").font(k.ty.text_small).color(k.c.text_faint).wrap()),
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
    vec![section(k, "Judge", Some(judge_note), judge), section(k, "Eval defaults", None, evals), section(k, "Logs", None, vec![logs])]
}

/// What a client said of its sign-in, in a line, and whether the line is a problem to act on.
pub fn sign_in_line(asked: &ClientSignIn, client: ChatClient) -> (String, bool) {
    match &asked.status {
        None if asked.checking => ("Checking…".to_owned(), false),
        None => ("Not checked yet".to_owned(), false),
        Some(Ok(SignIn::In { with: Some(how) })) => (format!("Signed in with {how}"), false),
        Some(Ok(SignIn::In { with: None })) => ("Signed in".to_owned(), false),
        Some(Ok(SignIn::Out)) => ("Not signed in. Run this in a terminal, then check again:".to_owned(), true),
        Some(Err(why)) => (format!("Couldn't ask {}: {}", client.label(), ui::clip(why, 120)), true),
    }
}

/// One client a chat can run on: whether it is signed in, as it says itself, with the command
/// that signs it in when it isn't.
fn client_row(s: &State, k: &Kit, client: ChatClient) -> El {
    let (f, slug) = (&s.settings, client.label().to_lowercase().replace(' ', "-"));
    let asked = f.sign_in(client);
    let (line, problem) = sign_in_line(asked, client);
    let status = text(line).font(k.ty.text_small).color(if problem { k.c.text_base } else { k.c.text_faint }).wrap().key(format!("settings-{slug}-sign-in"));
    let mut words = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(text(client.label()).font(k.ty.ui).color(k.c.text_base)).child(status);
    let mut controls = row().gap(8.0).items_center();
    if asked.signed_out() {
        words = words.child(ui::mono(k, sign_in_command(client)).key(format!("settings-{slug}-command")));
        let copied = f.sign_in_copied.is_some_and(|(of, _)| of == client);
        controls = controls.child(
            Button::new(if copied { "Copied" } else { "Copy command" })
                .variant(ButtonVariant::Neutral)
                .on_press(move |s: &mut State| copy_sign_in(s, client))
                .build(k)
                .key(format!("settings-{slug}-copy")),
        );
    }
    controls = controls.child(
        Button::new(if asked.checking { "Checking…" } else { "Check again" })
            .variant(ButtonVariant::Ghost)
            .disabled(asked.checking)
            .on_press(move |s: &mut State| check_sign_in(s, client))
            .build(k)
            .key(format!("settings-{slug}-check")),
    );
    row().w_full().gap(16.0).items_center().py(10.0).child(words).child(controls)
}

/// Accounts: what mirage reaches a model with. A chat on a client's engine runs on that
/// client's own sign-in, which the client answers for; everything mirage calls itself (the API
/// engine, runs, the judge) goes with a provider's API key.
fn accounts(s: &State, k: &Kit) -> Vec<El> {
    let f = &s.settings;
    let clients: Vec<El> = ChatClient::ALL.iter().map(|client| client_row(s, k, *client)).collect();
    // One block per provider, each saying what its key is for and what happens without it. A
    // provider with neither a key nor the shell's credentials says so as a warning: its models
    // fail when called, while the other provider's go on working.
    let keys: Vec<El> = MODEL_KEYS
        .iter()
        .map(|key| {
            let mut block = col().w_full().gap(8.0).py(10.0).child(key_block(f, k, key.kind)).child(text(key.note()).font(k.ty.text_small).color(k.c.text_faint).wrap());
            if let Some((_, why)) = f.uncredentialed.iter().find(|(p, _)| *p == key.provider) {
                block = block.child(col().w_full().key(format!("settings-{}-missing", key.slug)).child(ui::warning(k, &format!("{}.", ui::sentence(why)))));
            }
            block
        })
        .collect();
    let clients_note = "A chat on the Claude Code or Codex engine runs on that client's own sign-in. Mirage asks the client whether it is signed in, and never reads the sign-in.";
    let keys_note = "For the models Mirage calls itself: the API engine, runs and the judge. One per provider. A model's name says whose it is: sonnet-5-5 is Anthropic's, gpt-6-luna OpenAI's.";
    vec![section(k, "Clients", Some(clients_note), clients), section(k, "API keys", Some(keys_note), keys)]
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

    /// A client's row says what the client said, and only a sign-in to make or a client that
    /// couldn't be asked is a problem to act on.
    #[test]
    fn a_clients_line_says_what_it_said_of_its_sign_in() {
        let line = |status, checking| sign_in_line(&ClientSignIn { status, checking, again: false }, ChatClient::Codex);
        assert_eq!(line(None, true), ("Checking…".to_owned(), false));
        assert_eq!(line(None, false), ("Not checked yet".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::In { with: Some("ChatGPT".into()) })), false), ("Signed in with ChatGPT".to_owned(), false));
        // What it said before shows while it is asked again.
        assert_eq!(line(Some(Ok(SignIn::In { with: None })), true), ("Signed in".to_owned(), false));
        assert_eq!(line(Some(Ok(SignIn::Out)), false), ("Not signed in. Run this in a terminal, then check again:".to_owned(), true));
        assert_eq!(line(Some(Err("no `codex` on PATH".into())), false), ("Couldn't ask Codex: no `codex` on PATH".to_owned(), true));
        assert_eq!(ChatClient::ALL.map(sign_in_command), ["claude auth login", "codex login"]);
        let mut f = SettingsScreen::new(&Settings::default());
        f.sign_in_mut(ChatClient::Codex).status = Some(Ok(SignIn::Out));
        assert!(f.sign_in(ChatClient::Codex).signed_out() && !f.sign_in(ChatClient::ClaudeCode).signed_out());
    }
}
