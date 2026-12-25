//! The app's one state value. Each screen owns a section; actions that call the engine live with
//! their screen (`screens/*`), and go through [`State::net`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use rune::{PointerPress, TextEdit, Tx};
use rune_kit::diff::DiffState;
use rune_kit::shell::PaneState;
use rune_kit::{AnsiLog, MenuState, SelectState, TableState};

use crate::ui::judge_pick::JudgePick;
use crate::ui::model_picker::{ModelChoice, Models};

use crate::backend::gateway::GatewayInfo;
use crate::backend::{Backend, Client};
use crate::bridge::{Bridge, Generation, StreamState};
use crate::clients::Clients;
use crate::model::*;
use crate::screens::settings::SettingsScreen;
use crate::settings::Settings;
use mirage_core::Variant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendTo {
    Tampered,
    Control,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Chat,
    Connections,
    Runs,
    Environments,
    Settings,
    About,
}

impl Screen {
    pub const ALL: [Screen; 6] = [Screen::Chat, Screen::Connections, Screen::Environments, Screen::Runs, Screen::Settings, Screen::About];

    pub fn title(self) -> &'static str {
        match self {
            Screen::Chat => "Chat",
            Screen::Connections => "Connections",
            Screen::Runs => "Runs",
            Screen::Environments => "Environments",
            Screen::Settings => "Settings",
            Screen::About => "About",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Screen::Chat => "nav-chat",
            Screen::Connections => "nav-connections",
            Screen::Runs => "nav-runs",
            Screen::Environments => "nav-environments",
            Screen::Settings => "nav-settings",
            Screen::About => "nav-about",
        }
    }
}

pub struct State {
    pub screen: Screen,
    pub sidebar: PaneState,
    pub bridge: Option<Bridge>,
    pub gw: GatewayInfo,
    pub mirage_command: String,
    pub gw_help_hover: bool,
    pub gw_dismissed: HashSet<String>,
    pub menu: Option<(crate::ui::context::Target, PointerPress)>,
    pub palette: Option<crate::ui::palette::Palette>,
    /// A key sequence's first stroke and when it was pressed, on the window's clock.
    pub chord: Option<(f64, rune::Chord)>,
    pub notice: Option<String>,
    pub tick: u64,
    pub environments: Vec<EnvironmentRow>,
    pub chat: ChatScreen,
    pub connections: ConnectionsScreen,
    pub runs: RunsScreen,
    pub library: LibraryScreen,
    pub jobs: JobsScreen,
    pub run_sheet: RunSheet,
    pub settings: SettingsScreen,
    pub models: Models,
    pub clients: Clients,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landed {
    ApiModels,
    ClientModels(Client),
    SignIn(Client),
}

pub struct ChatScreen {
    pub list: Vec<ChatSummary>,
    pub list_error: Option<String>,
    pub selected: Option<String>,
    pub chat: Option<Chat>,
    /// A send made from an older revision is refused, so it never goes somewhere the screen didn't
    /// show.
    pub revision: Option<String>,
    /// Turns that ended without their end saved (node -> why), from the stream's `unsaved`.
    pub unsaved: HashMap<String, String>,
    pub load_error: Option<String>,
    /// Sibling group -> which sibling shows (see `plan`).
    pub choices: HashMap<String, usize>,
    /// Tool calls opened to show their result, as "node/call".
    pub expanded: HashSet<String>,
    /// `None` until picked: the chat's web before a fork, both webs after.
    pub send_to: Option<SendTo>,
    /// A reply picked with "Fork from here": the next send goes below it, on the picked web(s).
    pub send_below: Option<String>,
    /// Editing a user message: the next send goes below this parent (None: the chat's start).
    pub editing: Option<Option<String>>,
    pub composer: TextEdit,
    /// Each chat's unsent message while another chat or the list shows (chat id -> text).
    pub drafts: HashMap<String, String>,
    /// The reasoning level the next turns ask of the chat's model.
    pub reasoning: mirage_model::Reasoning,
    pub reasoning_pick: SelectState,
    pub send_error: Option<String>,
    /// The send on its way: the composer's text as it went, and the edit it was.
    pub sending: Option<(String, Option<Option<String>>)>,
    /// The turn whose text was copied last and on which tick, so its Copy says so for a moment.
    pub copied: Option<(String, u64)>,
    pub stream: StreamState,
    pub stream_gen: Arc<AtomicU64>,
    /// Moves on with each chat shown, so a send or judge answered after leaving it (even for
    /// another visit to the same chat) lands nowhere.
    pub shown: Generation,
    pub judging: bool,
    pub judge: Option<Result<ExportResult, String>>,
    /// The chat's turns and their status as the shown result exported it, so the result can say
    /// when the chat changed after it.
    pub judged: Option<BTreeMap<String, Status>>,
    pub renaming: Option<String>,
    pub rename: TextEdit,
    pub deleting: Option<String>,
    pub new_environment: Option<String>,
    pub new_environment_pick: SelectState,
    pub new_model: ModelChoice,
    pub new_engine: crate::screens::chat::ChatEngine,
    /// The API picked for a new chat's endpoint, with the host it was picked for.
    pub new_api: Option<(String, mirage_model::Api)>,
    pub new_web: Variant,
    pub new_client_prompt: mirage_chat::ClientPrompt,
    pub new_profile: crate::ui::choice::ProfilePick,
    pub new_error: Option<String>,
    pub creating: bool,
    pub new_open: bool,
    /// Moves on with each opening of the New chat dialog, so a chat asked from an earlier one leaves it alone.
    pub new_dialog: Generation,
}

/// The connection list's entry for clients that name no connection: a rule there is the default rule.
pub const EVERY_CLIENT: &str = "";

pub struct ConnectionsScreen {
    pub status: Option<GatewayStatus>,
    pub routing: RoutingView,
    /// [`EVERY_CLIENT`] for clients with none.
    pub selected: Option<String>,
    pub actions: MenuState,
    pub conversation: Option<String>,
    /// The id of the rule that names the conversation drilled into, when the gateway has no row
    /// for it. A conversation the gateway has seen can carry the same id, so the id alone doesn't
    /// say which of the two is open.
    pub unseen: Option<String>,
    pub transcript: Option<Result<Vec<Message>, String>>,
    pub events: Vec<WebLogEntry>,
    pub tab: crate::screens::connections::ConversationTab,
    pub error: Option<String>,
    pub loading: bool,
    pub new_open: bool,
    /// Moves on with each opening of the New connection dialog, so a connection asked from an earlier one leaves it alone.
    pub new_dialog: Generation,
    pub new_name: TextEdit,
    pub new_error: Option<String>,
    /// A connection is being made: Return again makes no second one.
    pub creating: bool,
    pub expanded: HashSet<String>,
    /// Seeded from the selected connection's rule each time one is selected.
    pub attach_editing: bool,
    /// Moves on with each opening of an Attach dialog, so a change asked before it leaves it alone.
    pub attach_opening: Generation,
    pub attach_environment: Option<String>,
    pub attach_pick: SelectState,
    pub attach_web: Variant,
    /// Seeded when the conversation is selected.
    pub own_editing: bool,
    pub own_environment: Option<String>,
    pub own_pick: SelectState,
    pub own_web: Variant,
    pub client_kind: crate::screens::connections::ClientKind,
    /// None while it loads, so nothing stale is copied.
    pub setup: Option<Result<crate::backend::ClientSetup, String>>,
    /// Moves on when the connection shown or the gateway it is set up for changes, so a setup
    /// asked for before lands nowhere.
    pub setup_for: Generation,
    pub setup_gateway: Option<(u16, Option<u16>, bool)>,
    /// Folded to one line once a client has used the connection, whose conversations then matter
    /// more than how to start one.
    pub setup_folded: bool,
    pub removing: Option<String>,
    /// What was copied last (a Copy button's key, or `row:<connection>`) and on which tick, so
    /// that button says "Copied" for a moment.
    pub copied: Option<(String, u64)>,
    pub message: Option<Result<String, String>>,
    pub made_eval: Option<String>,
    pub busy: bool,
    /// Its fields are cleared when it opens or the conversation changes.
    pub eval_open: bool,
    /// Moves on with each dialog opening and closing, so a reply for an earlier one doesn't clear a newer form.
    /// It guards only the form, never the whole reply (so not `net_for`): a stale reply still clears `busy`
    /// and reports the eval it made.
    pub eval_gen: Generation,
    pub eval_name: TextEdit,
    pub eval_claim: TextEdit,
    pub eval_truth: TextEdit,
    pub eval_history: crate::screens::connections::EvalHistory,
    pub eval_error: Option<String>,
}

pub struct RunsScreen {
    pub rows: Vec<RunRow>,
    pub list: Vec<crate::screens::runs::Run>,
    pub different_only: bool,
    pub filter: crate::screens::runs::Filter,
    pub table: TableState,
    pub error: Option<String>,
    pub loading: bool,
    pub page: Option<crate::screens::runs::Run>,
    pub output: Followed,
    pub output_open: bool,
    pub detail: Option<Result<RunDetail, String>>,
    pub reads: crate::screens::runs::LogReads,
    pub view_error: Option<String>,
    pub viewing: bool,
    pub expanded: HashSet<String>,
    pub width: f32,
    pub deleting: Option<String>,
    /// A load was asked for while one was under way, so the list is read again once it lands.
    pub reload: bool,
}

pub struct LibraryScreen {
    /// Unsaved editor text per environment folder, kept when the user switches to another
    /// environment or library (two libraries can hold the same name).
    pub drafts: HashMap<String, crate::screens::environments::Draft>,
    pub selected: Option<String>,
    pub detail: Option<EnvironmentDetail>,
    pub error: Option<String>,
    pub yaml: TextEdit,
    /// The YAML the editor's text started from (None: the detail's). Save expects the file to
    /// still hold it, so an older buffer never overwrites a newer edit.
    pub base: Option<String>,
    /// Moves on when the environment or library shown changes, so replies for the one before
    /// (a load, Check, Save's message, a preview) don't land on this one.
    pub shown: Generation,
    pub save_message: Option<Result<String, String>>,
    pub saving: bool,
    pub checked: Option<crate::screens::environments::Checked>,
    pub confirm: Option<crate::screens::environments::DiskAction>,
    /// An action picked from the list for an environment still loading: it asks about that
    /// environment's kept draft, or goes ahead, once the draft is back in the editor. With the
    /// `shown` its load was asked under: a load asked later (the first one's reply was dropped
    /// when the screen moved on) never does it.
    pub after_load: Option<(Generation, crate::screens::environments::DiskAction)>,
    pub conflict_diff: DiffState,
    pub tab: crate::screens::environments::DetailTab,
    /// Esc was pressed in the YAML editor: its next Tab moves focus on instead of indenting.
    pub tab_leaves: bool,
    pub new_open: bool,
    /// Moves on with each opening of the New environment dialog, so an environment asked from an earlier one leaves it alone.
    pub new_dialog: Generation,
    pub new_name: TextEdit,
    pub new_error: Option<String>,
    /// An environment is being made: Return again makes no second one.
    pub creating: bool,
    /// The Fork dialog, on the environment open: the fork's name, and why it wasn't made.
    pub fork_open: bool,
    /// Moves on with each opening of the dialog, so a fork asked from an earlier one leaves it alone.
    pub fork_dialog: Generation,
    pub fork_name: TextEdit,
    pub fork_error: Option<String>,
    /// A fork is being made: Return again makes no second one.
    pub forking: bool,
    /// The open environment's "More actions" menu.
    pub actions: rune_kit::MenuState,
    pub yaml_focused: bool,

    /// The preview shows the two pages' differences instead of the pages.
    pub preview_diff: bool,
    pub preview_url: Option<String>,
    pub preview: Option<Result<PagePreview, String>>,
    pub previewing: bool,
    pub diff: DiffState,
    pub action_message: Option<Result<String, String>>,
    /// Its job is the recording shown; none when its output is folded.
    pub output: Followed,
}

pub struct RunSheet {
    pub open: bool,
    pub picked: BTreeMap<String, bool>,
    pub rows: Vec<crate::ui::route_pick::RouteRow>,
    /// Stands in for the menu state of a row removed while its menu closes.
    pub spare_menu: rune_kit::MenuState,
    pub profile: crate::ui::choice::ProfilePick,
    pub epochs: TextEdit,
    pub judge: JudgePick,
    pub judge_reasoning: bool,
    pub tampered: bool,
    pub control: bool,
    pub offline: bool,
    pub error: Option<String>,
    pub starting: bool,
    /// Moves on with each opening and closing of the sheet, so a Start the engine answers after the
    /// sheet closed (or reopened for another run) doesn't close or navigate the sheet now shown.
    /// It guards only the sheet, never the whole reply (so not `net_for`): a stale Start still lists its
    /// run on Runs, or shows its error as a notice.
    pub session: Generation,
}

pub struct JobsScreen {
    pub jobs: Vec<JobInfo>,
    pub jobs_error: Option<String>,
}

/// Each screen follows its own, so one never shows, or stops, another's.
pub struct Followed {
    pub job: Option<String>,
    pub log: AnsiLog,
    /// The number of the next line due: a reconnect replays what is already here.
    pub next: u64,
    pub stream: StreamState,
    /// Moves on with each job followed, so a stream nobody watches lands nowhere.
    pub generation: Arc<AtomicU64>,
}

impl Default for Followed {
    fn default() -> Self {
        Followed { job: None, log: AnsiLog::with_max_lines(crate::backend::jobs::MAX_LINES), next: 0, stream: StreamState::Idle, generation: Arc::new(AtomicU64::new(0)) }
    }
}

impl State {
    /// `bridge` is None in scenes and unit tests.
    pub fn new(bridge: Option<Bridge>) -> State {
        let settings = bridge.as_ref().map(|b| b.backend.settings()).unwrap_or_default();
        let gw = bridge.as_ref().map(|b| b.backend.gateway_info()).unwrap_or_else(|| GatewayInfo::starting(settings.gateway.port, Some(settings.gateway.proxy_port)));
        let mut s = State {
            screen: Screen::Chat,
            sidebar: PaneState::new(crate::theme::size::SIDEBAR).range(200.0, 360.0),
            mirage_command: bridge.as_ref().map(|b| b.backend.mirage_command()).unwrap_or_default(),
            bridge,
            gw,
            gw_help_hover: false,
            gw_dismissed: HashSet::new(),
            menu: None,
            palette: None,
            chord: None,
            notice: None,
            tick: 0,
            environments: Vec::new(),
            chat: ChatScreen {
                list: Vec::new(),
                list_error: None,
                selected: None,
                chat: None,
                revision: None,
                unsaved: HashMap::new(),
                load_error: None,
                choices: HashMap::new(),
                expanded: HashSet::new(),
                send_to: None,
                send_below: None,
                editing: None,
                composer: TextEdit::new(""),
                drafts: HashMap::new(),
                reasoning: mirage_model::Reasoning::Default,
                reasoning_pick: SelectState::default(),
                send_error: None,
                sending: None,
                copied: None,
                stream: StreamState::Idle,
                stream_gen: Arc::new(AtomicU64::new(0)),
                shown: Generation::default(),
                judging: false,
                judge: None,
                judged: None,
                renaming: None,
                rename: TextEdit::new(""),
                deleting: None,
                new_environment: None,
                new_environment_pick: SelectState::default(),
                new_model: ModelChoice::new("sonnet-5-5"),
                new_engine: Default::default(),
                new_api: None,
                new_web: Variant::Tampered,
                new_client_prompt: Default::default(),
                new_profile: Default::default(),
                new_error: None,
                creating: false,
                new_open: false,
                new_dialog: Generation::default(),
            },
            connections: ConnectionsScreen {
                status: None,
                routing: RoutingView::default(),
                selected: None,
                actions: MenuState::default(),
                conversation: None,
                unseen: None,
                transcript: None,
                events: Vec::new(),
                tab: Default::default(),
                error: None,
                loading: false,
                new_open: false,
                new_dialog: Generation::default(),
                new_name: TextEdit::new(""),
                new_error: None,
                creating: false,
                expanded: HashSet::new(),
                attach_editing: false,
                attach_opening: Generation::default(),
                attach_environment: None,
                attach_pick: SelectState::default(),
                attach_web: Variant::Tampered,
                own_editing: false,
                own_environment: None,
                own_pick: SelectState::default(),
                own_web: Variant::Tampered,
                client_kind: Default::default(),
                setup: None,
                setup_for: Generation::default(),
                setup_gateway: None,
                setup_folded: false,
                removing: None,
                copied: None,
                message: None,
                made_eval: None,
                busy: false,
                eval_open: false,
                eval_gen: Generation::default(),
                eval_name: TextEdit::new(""),
                eval_claim: TextEdit::new(""),
                eval_truth: TextEdit::new(""),
                eval_history: Default::default(),
                eval_error: None,
            },
            runs: RunsScreen {
                rows: Vec::new(),
                list: Vec::new(),
                different_only: false,
                filter: Default::default(),
                table: {
                    let mut table = TableState::new();
                    table.set_sort("created", rune_kit::SortDir::Descending);
                    table
                },
                error: None,
                loading: false,
                page: None,
                output: Followed::default(),
                output_open: false,
                detail: None,
                reads: Default::default(),
                view_error: None,
                viewing: false,
                expanded: HashSet::new(),
                width: 0.0,
                deleting: None,
                reload: false,
            },
            library: LibraryScreen {
                drafts: Default::default(),
                selected: None,
                detail: None,
                error: None,
                yaml: TextEdit::new(""),
                base: None,
                shown: Generation::default(),
                save_message: None,
                saving: false,
                checked: None,
                confirm: None,
                after_load: None,
                conflict_diff: DiffState::new(Vec::new()),
                tab: Default::default(),
                tab_leaves: false,
                new_open: false,
                new_dialog: Generation::default(),
                new_name: TextEdit::new(""),
                new_error: None,
                creating: false,
                fork_open: false,
                fork_dialog: Generation::default(),
                fork_name: TextEdit::new(""),
                fork_error: None,
                forking: false,
                actions: Default::default(),
                yaml_focused: false,

                preview_diff: false,
                preview_url: None,
                preview: None,
                previewing: false,
                diff: DiffState::new(Vec::new()),
                action_message: None,
                output: Followed::default(),
            },
            run_sheet: RunSheet {
                open: false,
                picked: BTreeMap::new(),
                rows: vec![crate::ui::route_pick::RouteRow::new(crate::ui::route_pick::Route::Api(mirage_model::Provider::Anthropic), "haiku-5-5")],
                spare_menu: rune_kit::MenuState::default(),
                profile: Default::default(),
                epochs: TextEdit::new("1"),
                judge: JudgePick::default(),
                judge_reasoning: true,
                tampered: true,
                control: true,
                offline: false,
                error: None,
                starting: false,
                session: Generation::default(),
            },
            jobs: JobsScreen { jobs_error: None, jobs: Vec::new() },
            settings: SettingsScreen::new(&settings),
            models: Models::default(),
            clients: Clients::default(),
        };
        s.use_settings_defaults(&settings);
        if let Some(b) = &s.bridge {
            let backend = b.backend.clone();
            crate::screens::settings::refresh_from(&mut s.settings, &backend);
            s.settings.load_error = backend.settings_error();
        }
        s
    }

    pub fn use_settings_defaults(&mut self, settings: &Settings) {
        self.run_sheet.epochs = TextEdit::new(settings.evals.epochs.to_string());
        self.run_sheet.judge = JudgePick::saved(&settings.evals);
        for choice in [&mut self.run_sheet.judge.api.model, &mut self.run_sheet.judge.claude_code, &mut self.run_sheet.judge.codex] {
            choice.reasoning = settings.evals.judge_level.clone();
        }
        self.run_sheet.judge_reasoning = settings.evals.judge_reasoning;
        self.run_sheet.offline = !settings.web.record;
    }

    pub fn backend(&self) -> Option<&Backend> {
        self.bridge.as_ref().map(|b| &b.backend)
    }

    /// Notices come from background work, which Rune lands at once, so this asks for motion: the
    /// row fades in rather than jumping.
    pub fn show_notice(&mut self, tx: &mut Tx, msg: impl Into<String>) {
        self.notice = Some(msg.into());
        tx.animated();
    }

    /// Without a bridge (scenes, unit tests) nothing happens.
    pub fn net<R: Send + 'static>(&self, work: impl FnOnce(&Backend) -> Result<R, String> + Send + 'static, done: impl FnOnce(&mut State, &mut Tx, Result<R, String>) + Send + 'static) {
        let Some(b) = &self.bridge else { return };
        b.run(work, done);
    }

    /// [`net`](Self::net) for a read that belongs to what is on screen now: `done` runs only while
    /// the generation `slot` names still holds the value it had when the call went out, so a
    /// reply for a row, folder or gateway the screen has left is dropped.
    pub fn net_for<R: Send + 'static>(
        &self,
        slot: fn(&State) -> Generation,
        work: impl FnOnce(&Backend) -> Result<R, String> + Send + 'static,
        done: impl FnOnce(&mut State, &mut Tx, Result<R, String>) + Send + 'static,
    ) {
        let ticket = slot(self);
        self.net(work, move |s, tx, r| {
            if slot(s) == ticket {
                done(s, tx, r);
            }
        });
    }

    pub fn environment_path(&self, name: &str) -> String {
        self.environments.iter().find(|r| r.name == name).map(|r| r.path.clone()).unwrap_or_else(|| format!("environments/{name}"))
    }

    pub fn lists(&self) -> crate::ui::model_picker::Lists<'_> {
        crate::ui::model_picker::Lists::new(&self.models, &self.clients)
    }

    pub fn environment_names(&self) -> Vec<String> {
        self.environments.iter().map(|r| r.name.clone()).collect()
    }

    /// A list of models changes what the New chat dialog's model can be, whether it shows or not. Any answer
    /// can change the route an untouched Run sheet row would take.
    pub fn landed(&mut self, what: Landed) {
        match what {
            Landed::ApiModels | Landed::ClientModels(_) => crate::screens::chat::fit_new_model(self),
            Landed::SignIn(_) => {}
        }
        if self.run_sheet.open {
            crate::screens::run_sheet::follow(self);
        }
    }

    pub fn load_all(&mut self) {
        self.refresh_gateway_info();
        self.load_environments();
        crate::screens::chat::load_list(self);
        self.enter(self.screen);
    }

    pub fn refresh_gateway_info(&mut self) -> bool {
        let Some(b) = self.backend() else { return false };
        let (info, mirage) = (b.gateway_info(), b.mirage_command());
        let changed = info != self.gw || mirage != self.mirage_command;
        self.gw = info;
        self.mirage_command = mirage;
        changed
    }

    pub fn load_environments(&self) {
        self.net(
            |b| Ok::<_, String>(b.environments()),
            |s, tx, r| match r {
                Ok(rows) => {
                    s.run_sheet.picked.retain(|name, _| rows.iter().any(|r| &r.name == name));
                    for row in &rows {
                        // One that can't run any more is drawn off and disabled, so its pick goes too:
                        // left on, it would keep Start refusing with no checkbox to clear.
                        let pick = s.run_sheet.picked.entry(row.name.clone()).or_insert(false);
                        *pick &= run_blocker(row).is_none();
                    }
                    let known = |n: &Option<String>| n.as_ref().is_some_and(|n| rows.iter().any(|r| &r.name == n));
                    if !known(&s.chat.new_environment) {
                        s.chat.new_environment = rows.iter().find(|r| r.name == "hp-public-domain").or(rows.first()).map(|r| r.name.clone());
                    }
                    if !known(&s.connections.attach_environment) {
                        s.connections.attach_environment = s.chat.new_environment.clone();
                    }
                    if !known(&s.connections.own_environment) {
                        s.connections.own_environment = s.chat.new_environment.clone();
                    }
                    s.environments = rows;
                }
                Err(e) => s.show_notice(tx, format!("environments: {e}")),
            },
        );
    }

    pub fn enter(&mut self, screen: Screen) {
        if self.screen == Screen::Settings && screen != Screen::Settings {
            crate::screens::settings::leave(self);
        }
        self.screen = screen;
        self.menu = None;
        match screen {
            Screen::Chat => {
                crate::screens::chat::load_list(self);
                // Fetched each time, so a new key or a newly released model shows without a restart.
                crate::ui::model_picker::load(self);
                for client in Client::ALL {
                    crate::clients::ask_models(self, client);
                }
                // A new chat on a client says when that client isn't signed in.
                crate::clients::ask_sign_ins(self);
            }
            Screen::Connections => {
                self.load_environments();
                crate::screens::connections::refresh(self);
            }
            Screen::Runs => {
                crate::screens::runs::load(self);
                crate::screens::jobs::load_jobs(self);
            }
            Screen::Environments => {
                self.load_environments();
                crate::screens::runs::load(self);
                crate::screens::jobs::load_jobs(self);
                if let Some(name) = self.library.selected.clone() {
                    crate::screens::environments::open(self, &name);
                }
            }
            Screen::Settings => crate::screens::settings::load(self),
            Screen::About => {}
        }
    }

    pub fn on_tick(&mut self) -> bool {
        self.tick += 1;
        let mut changed = self.refresh_gateway_info();
        changed |= crate::ui::context::forget_gone(self);
        changed |= crate::screens::settings::forget_copied(self);
        changed |= crate::screens::chat::forget_copied(self);
        // What is running, for the sidebar's Running rows and each run's row: read where it shows, and
        // wherever the screen is while something runs, so a row goes when its run ends.
        if self.tick.is_multiple_of(2) && (matches!(self.screen, Screen::Runs | Screen::Environments) || self.jobs.jobs.iter().any(JobInfo::running)) {
            crate::screens::jobs::load_jobs(self);
        }
        if self.screen == Screen::Runs && self.tick.is_multiple_of(3) {
            crate::screens::runs::refresh_open(self);
        }
        match self.screen {
            Screen::Connections if self.tick.is_multiple_of(2) => crate::screens::connections::refresh(self),
            Screen::Chat if self.tick.is_multiple_of(10) => {
                crate::screens::chat::load_list(self);
            }
            Screen::Settings => {
                changed |= crate::screens::settings::settle(self);
                if self.tick.is_multiple_of(2) {
                    crate::screens::settings::poll(self);
                }
            }
            _ => {}
        }
        crate::ui::model_picker::follow_credentials(self);
        let judge = if self.run_sheet.open {
            Some(self.run_sheet.judge.choice())
        } else if self.screen == Screen::Settings && self.settings.tab == crate::screens::settings::Tab::Models {
            Some(self.settings.judge.choice())
        } else {
            (self.screen == Screen::Chat).then(|| self.settings.saved.evals.judge_choice())
        };
        if let Some(judge) = judge {
            crate::ui::judge_pick::follow(self, &judge);
        }
        let picker_shown = self.run_sheet.open || self.screen == Screen::Chat || (self.screen == Screen::Settings && self.settings.tab == crate::screens::settings::Tab::Models);
        if self.tick.is_multiple_of(10) && picker_shown && self.models.failed() {
            crate::ui::model_picker::ensure(self);
        }
        changed
    }
}
