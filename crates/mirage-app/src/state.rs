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

/// The webs a chat message goes to: one, or both (a fork, or each column on its own web).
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
    /// The gateway as the top bar shows it (refreshed every second).
    pub gw: GatewayInfo,
    /// `mirage` as the copied commands spell it (see `Backend::mirage_command`).
    pub mirage_command: String,
    /// The pointer is on the top bar's info icon, so its tip shows.
    pub gw_help_hover: bool,
    /// Where each moved-aside `gateway.json` the user dismissed from the top bar went.
    pub gw_dismissed: HashSet<String>,
    /// The top bar's list of what is running, open.
    pub activity: MenuState,
    /// The right-click menu open on a job, environment, run, conversation, page, call or message
    /// ([`crate::ui::context`]), and where it opened.
    pub menu: Option<(crate::ui::context::Target, PointerPress)>,
    /// A one-off message from an action that failed outside any screen's own error slot.
    pub notice: Option<String>,
    pub tick: u64,
    pub environments: Vec<EnvironmentRow>,
    pub chat: ChatScreen,
    pub connections: ConnectionsScreen,
    pub runs: RunsScreen,
    pub library: LibraryScreen,
    pub jobs: JobsScreen,
    /// The Run sheet, over whichever screen opened it.
    pub run_sheet: RunSheet,
    pub settings: SettingsScreen,
    /// The models the credentials can use, which every model picker offers.
    pub models: Models,
    /// What each client offers and said of its sign-in ([`crate::clients`]).
    pub clients: Clients,
}

/// An answer the app was waiting on landed ([`State::landed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landed {
    /// The providers' lists of models ([`crate::ui::model_picker::load`]).
    ApiModels,
    /// A client's list of the models it offers ([`crate::clients::ask_models`]).
    ClientModels(Client),
    /// What a client said of its sign-in ([`crate::clients::ask_sign_in`]).
    SignIn(Client),
}

pub struct ChatScreen {
    pub list: Vec<ChatSummary>,
    pub list_error: Option<String>,
    pub selected: Option<String>,
    pub chat: Option<Chat>,
    /// The chat file's revision the shown copy is at (from the stream's `chat` and `node`
    /// events): a send made from an older copy is refused, so it never goes somewhere the screen
    /// didn't show.
    pub revision: Option<String>,
    /// Turns that ended without their end saved (node -> why), from the stream's `unsaved`.
    pub unsaved: HashMap<String, String>,
    pub load_error: Option<String>,
    /// Sibling group -> which sibling shows (see `plan`).
    pub choices: HashMap<String, usize>,
    /// Tool calls opened to show their result, as "node/call".
    pub expanded: HashSet<String>,
    /// Where Send goes, as the composer's picker shows it. `None` until picked: the chat's web
    /// before a fork, both webs after ([`crate::screens::chat::send_to`]).
    pub send_to: Option<SendTo>,
    /// A reply picked with "Fork from here": the next send goes below it, on the picked web(s).
    pub send_below: Option<String>,
    /// Editing a user message: the next send goes below this parent (None: the chat's start).
    pub editing: Option<Option<String>>,
    pub composer: TextEdit,
    pub send_error: Option<String>,
    pub sending: bool,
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
    /// The chat the rename dialog is for, and the title being typed.
    pub renaming: Option<String>,
    pub rename: TextEdit,
    /// The chat the delete confirmation is for.
    pub deleting: Option<String>,
    pub new_environment: Option<String>,
    pub new_environment_pick: SelectState,
    /// The model a new chat runs.
    pub new_model: ModelChoice,
    pub new_engine: crate::screens::chat::ChatEngine,
    pub new_web: Variant,
    /// Whether a new chat on Claude Code or Codex replaces the client's own system prompt.
    pub new_client_prompt: mirage_chat::ClientPrompt,
    pub new_error: Option<String>,
    pub creating: bool,
    /// The New chat dialog is open.
    pub new_open: bool,
}

/// The connection list's entry for clients that name no connection: a rule there is the default rule.
pub const EVERY_CLIENT: &str = "";

pub struct ConnectionsScreen {
    pub status: Option<GatewayStatus>,
    /// What the gateway routes, as one read of it gave it: the default rule, each connection
    /// with its conversations, and the conversations on no connection, every conversation with
    /// the rule it reads and that rule's tier.
    pub routing: RoutingView,
    /// The connection shown ([`EVERY_CLIENT`] for clients with none).
    pub selected: Option<String>,
    /// The connection header's ⋯ menu.
    pub actions: MenuState,
    /// The conversation drilled into: the detail shows it instead of its connection.
    pub conversation: Option<String>,
    /// The id of the rule that names the conversation drilled into, when the gateway has no row
    /// for it. A conversation the gateway has seen can carry the same id, so the id alone doesn't
    /// say which of the two is open.
    pub unseen: Option<String>,
    pub transcript: Option<Result<Vec<Message>, String>>,
    /// The web log of the conversation shown.
    pub events: Vec<WebLogEntry>,
    /// The conversation's view.
    pub tab: crate::screens::connections::ConversationTab,
    pub error: Option<String>,
    pub loading: bool,
    /// The New connection dialog is open, the name typed in it, and why Create failed.
    pub new_open: bool,
    pub new_name: TextEdit,
    pub new_error: Option<String>,
    /// Tool calls in the transcript opened to show their result.
    pub expanded: HashSet<String>,
    /// The connection's environment picker: open, and what it holds (seeded from the selected
    /// connection's rule each time one is selected).
    pub attach_editing: bool,
    pub attach_environment: Option<String>,
    pub attach_pick: SelectState,
    pub attach_web: Variant,
    /// The same for the conversation shown (seeded when it is selected).
    pub own_editing: bool,
    pub own_environment: Option<String>,
    pub own_pick: SelectState,
    pub own_web: Variant,
    /// Which client's recipe the setup panel shows.
    pub client_kind: crate::screens::connections::ClientKind,
    /// The selected connection's setup; None while it loads (no Copy then, so nothing stale is
    /// copied).
    pub setup: Option<Result<crate::backend::ClientSetup, String>>,
    /// Moves on when the connection shown or the gateway it is set up for changes, so a setup
    /// asked for before lands nowhere.
    pub setup_for: Generation,
    /// The gateway the setup was made for (port, proxy port, running).
    pub setup_gateway: Option<(u16, Option<u16>, bool)>,
    /// The setup panel is folded to one line: a client has used the connection, so its
    /// conversations matter more than how to start one. Set when a used connection is selected or
    /// first used.
    pub setup_folded: bool,
    /// The connection Remove is asking about.
    pub removing: Option<String>,
    /// What was copied last (a Copy button's key, or `row:<connection>`) and on which tick, so
    /// that button says "Copied" for a moment.
    pub copied: Option<(String, u64)>,
    pub message: Option<Result<String, String>>,
    /// The eval the last Make eval made, for the message's "Run it…".
    pub made_eval: Option<String>,
    pub busy: bool,
    /// The Make an eval dialog for the conversation shown: open, its fields (cleared when it
    /// opens or the conversation changes) and why Make eval failed.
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
    /// What the list shows, in order: the runs going on top, then the finished ones the filter passes.
    pub list: Vec<crate::screens::runs::Run>,
    pub different_only: bool,
    /// Every run, evals only, or chats only.
    pub filter: crate::screens::runs::Filter,
    pub table: TableState,
    pub error: Option<String>,
    pub loading: bool,
    /// The run whose page is open: a log, a run this session started (before its log exists too),
    /// or both, kept current as jobs and logs are listed again.
    pub page: Option<crate::screens::runs::Run>,
    /// The output of the open page's run, followed for this page alone.
    pub output: Followed,
    /// The finished page's output is unfolded.
    pub output_open: bool,
    pub detail: Option<Result<RunDetail, String>>,
    /// The latest read of the open log, by number: a reply to an earlier one is dropped, so a
    /// slow read of a growing log never replaces a newer one.
    pub read: u64,
    /// A read of the open log is under way, so the page's refresh doesn't ask again.
    pub reading: bool,
    /// The open page's run had ended when its log was last read, so nothing it reads would change.
    pub read_ended: bool,
    pub view_error: Option<String>,
    pub viewing: bool,
    /// Tool calls in the run's transcripts opened to show their result.
    pub expanded: HashSet<String>,
    /// The table's width, as last laid out: the narrower it is, the fewer columns it shows.
    pub width: f32,
    /// The log the delete confirmation is for.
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
    /// What Check found in the editor's text, and that text.
    pub checked: Option<crate::screens::environments::Checked>,
    /// An action that reads the saved file, asking about unsaved edits first.
    pub confirm: Option<crate::screens::environments::DiskAction>,
    /// An action picked from the list for an environment still loading: it asks about that
    /// environment's kept draft, or goes ahead, once the draft is back in the editor. With the
    /// `shown` its load was asked under: a load asked later (the first one's reply was dropped
    /// when the screen moved on) never does it.
    pub after_load: Option<(Generation, crate::screens::environments::DiskAction)>,
    /// What changed on disk under unsaved edits (opened → on disk now).
    pub conflict_diff: DiffState,
    /// Under the pages: the editor or the page preview.
    pub tab: crate::screens::environments::DetailTab,
    /// Esc was pressed in the YAML editor: its next Tab moves focus on instead of indenting.
    pub tab_leaves: bool,
    /// The New environment dialog is open, the name typed in it, and why Create failed.
    pub new_open: bool,
    pub new_name: TextEdit,
    pub new_error: Option<String>,

    pub preview_url: Option<String>,
    pub preview: Option<Result<PagePreview, String>>,
    pub previewing: bool,
    pub diff: DiffState,
    pub action_message: Option<Result<String, String>>,
    /// The recording whose output shows under its line on the environment, followed for this screen
    /// alone: its job is the recording shown, none when its output is folded.
    pub output: Followed,
}

/// The Run sheet's form: what `mirage run` takes.
pub struct RunSheet {
    pub open: bool,
    /// Every environment in the library, ticked or not.
    pub picked: BTreeMap<String, bool>,
    /// The models to run, one picker each.
    pub models: Vec<ModelChoice>,
    /// What answers the samples: the API, a client, or whichever can for each model.
    pub engine: mirage_eval::judges::JudgeWith,
    pub epochs: TextEdit,
    /// The judge: what its verdicts go through, and each engine's model.
    pub judge: JudgePick,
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

/// The app's jobs: no screen of their own.
pub struct JobsScreen {
    pub jobs: Vec<JobInfo>,
    pub jobs_error: Option<String>,
}

/// One job's output as one screen follows it (a run on its page, a recording on its environment):
/// each screen follows its own, so one never shows, or stops, another's.
pub struct Followed {
    /// The job whose output `log` holds.
    pub job: Option<String>,
    pub log: AnsiLog,
    /// The number of the next line due: a reconnect replays what is already here.
    pub next: u64,
    pub stream: StreamState,
    /// Moves on with each job followed, so a stream nobody watches lands nowhere.
    pub generation: Arc<AtomicU64>,
    /// The job as it ended, once its stream says so.
    pub ended: Option<JobInfo>,
}

impl Default for Followed {
    fn default() -> Self {
        Followed { job: None, log: AnsiLog::with_max_lines(crate::backend::jobs::MAX_LINES), next: 0, stream: StreamState::Idle, generation: Arc::new(AtomicU64::new(0)), ended: None }
    }
}

impl State {
    /// The app as it starts: nothing loaded. `bridge` is None in scenes and unit tests.
    pub fn new(bridge: Option<Bridge>) -> State {
        let settings = bridge.as_ref().map(|b| b.backend.settings()).unwrap_or_default();
        let gw = bridge.as_ref().map(|b| b.backend.gateway_info()).unwrap_or_else(|| GatewayInfo::starting(settings.gateway.port, Some(settings.gateway.proxy_port)));
        let mut s = State {
            screen: Screen::Chat,
            sidebar: PaneState::new(200.0).range(160.0, 320.0),
            mirage_command: bridge.as_ref().map(|b| b.backend.mirage_command()).unwrap_or_default(),
            bridge,
            gw,
            gw_help_hover: false,
            gw_dismissed: HashSet::new(),
            activity: MenuState::default(),
            menu: None,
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
                send_error: None,
                sending: false,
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
                new_web: Variant::Tampered,
                new_client_prompt: Default::default(),
                new_error: None,
                creating: false,
                new_open: false,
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
                new_name: TextEdit::new(""),
                new_error: None,
                expanded: HashSet::new(),
                attach_editing: false,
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
                table: TableState::new(),
                error: None,
                loading: false,
                page: None,
                output: Followed::default(),
                output_open: false,
                detail: None,
                read: 0,
                reading: false,
                read_ended: false,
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
                new_name: TextEdit::new(""),
                new_error: None,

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
                models: vec![ModelChoice::new("haiku-5-5")],
                engine: mirage_eval::judges::JudgeWith::Automatic,
                epochs: TextEdit::new("1"),
                // `use_settings_defaults` below picks the judge Settings name.
                judge: JudgePick::default(),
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
        self.run_sheet.judge = JudgePick::of(&settings.evals.judge_choice());
        self.run_sheet.offline = !settings.web.record;
    }

    pub fn backend(&self) -> Option<&Backend> {
        self.bridge.as_ref().map(|b| &b.backend)
    }

    /// Shows `msg` under the gateway line. Notices come from background work, which Rune lands at
    /// once, so this asks for motion: the row fades in and the screen glides down to make room
    /// instead of jumping a row.
    pub fn show_notice(&mut self, tx: &mut Tx, msg: impl Into<String>) {
        self.notice = Some(msg.into());
        tx.animated();
    }

    /// Runs `work` against the engine off the UI thread, then `done` with its result. Without a
    /// bridge (scenes, unit tests) nothing happens.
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

    /// The environment folder to send the engine for an environment name.
    pub fn environment_path(&self, name: &str) -> String {
        self.environments.iter().find(|r| r.name == name).map(|r| r.path.clone()).unwrap_or_else(|| format!("environments/{name}"))
    }

    /// The lists a model picker reads: the providers' and each client's.
    pub fn lists(&self) -> crate::ui::model_picker::Lists<'_> {
        crate::ui::model_picker::Lists::new(&self.models, &self.clients)
    }

    pub fn environment_names(&self) -> Vec<String> {
        self.environments.iter().map(|r| r.name.clone()).collect()
    }

    /// `what` landed: the screens that follow it are told. A list of models changes what the New chat dialog's
    /// model can be, whether it shows or not; a sign-in is read where it shows, as each view draws.
    pub fn landed(&mut self, what: Landed) {
        match what {
            Landed::ApiModels | Landed::ClientModels(_) => crate::screens::chat::fit_new_model(self),
            Landed::SignIn(_) => {}
        }
    }

    /// Everything the app shows at start.
    pub fn load_all(&mut self) {
        self.refresh_gateway_info();
        self.load_environments();
        crate::screens::chat::load_list(self);
        self.enter(self.screen);
    }

    /// The gateway's state for the top bar, read from the engine (cheap: no thread).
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

    /// Switching to a screen refreshes what it shows.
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
                // Its runs, for the line that says how often an eval ran; its recordings and previews.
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

    /// Once a second, from the ticker thread: the top bar, and what's on screen and live.
    pub fn on_tick(&mut self) -> bool {
        self.tick += 1;
        let mut changed = self.refresh_gateway_info();
        changed |= crate::ui::context::forget_gone(self);
        changed |= crate::screens::settings::forget_copied(self);
        // What is running, for the top bar's count and each run's row: read where it shows, and
        // wherever the screen is while something runs, so the count goes when it ends.
        if self.tick.is_multiple_of(2) && (matches!(self.screen, Screen::Runs | Screen::Environments) || self.jobs.jobs.iter().any(JobInfo::running)) {
            crate::screens::jobs::load_jobs(self);
        }
        // An open run that is going reads its log again for the samples it has scored since.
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
        // The keys arrive after launch, under a model list already fetched: it is fetched again
        // once the engine has credentials the list says a provider lacks.
        crate::ui::model_picker::follow_credentials(self);
        // A form that shows a judge asks the client its judge turns on, one at a time.
        let judge = if self.run_sheet.open {
            Some(self.run_sheet.judge.choice())
        } else if self.screen == Screen::Settings && self.settings.tab == crate::screens::settings::Tab::Models {
            Some(self.settings.judge.choice())
        } else {
            // The chat screen's Judge button says what would judge.
            (self.screen == Screen::Chat).then(|| self.settings.saved.evals.judge_choice())
        };
        if let Some(judge) = judge {
            crate::ui::judge_pick::follow(self, &judge);
        }
        // A list a provider's API didn't answer for is tried again, while a picker shows.
        let picker_shown = self.run_sheet.open || self.screen == Screen::Chat || (self.screen == Screen::Settings && self.settings.tab == crate::screens::settings::Tab::Models);
        if self.tick.is_multiple_of(10) && picker_shown && self.models.failed() {
            crate::ui::model_picker::ensure(self);
        }
        changed
    }
}
