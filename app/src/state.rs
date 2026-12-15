//! The app's one state value. Each screen owns a section; actions that call the daemon live with
//! their screen (`screens/*`), and go through [`State::net`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use rune::{PointerPress, TextEdit, Tx};
use rune_kit::diff::DiffState;
use rune_kit::shell::PaneState;
use rune_kit::{AnsiLog, SelectState, TableState};

use crate::api::{self, Client};
use crate::bridge::{Bridge, StreamState};
use crate::model::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Chat,
    Gateway,
    Runs,
    Builder,
    Launcher,
}

impl Screen {
    pub const ALL: [Screen; 5] = [Screen::Chat, Screen::Gateway, Screen::Runs, Screen::Builder, Screen::Launcher];

    pub fn title(self) -> &'static str {
        match self {
            Screen::Chat => "Chat",
            Screen::Gateway => "Gateway",
            Screen::Runs => "Runs",
            Screen::Builder => "Builder",
            Screen::Launcher => "Launcher",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Screen::Chat => "nav-chat",
            Screen::Gateway => "nav-gateway",
            Screen::Runs => "nav-runs",
            Screen::Builder => "nav-builder",
            Screen::Launcher => "nav-launcher",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Conn {
    Unknown,
    Up,
    Down(String),
}

pub struct State {
    pub screen: Screen,
    pub sidebar: PaneState,
    pub bridge: Option<Bridge>,
    pub url: String,
    pub token_missing: bool,
    /// Where the token should be, for the connection bar.
    pub token_hint: String,
    pub conn: Conn,
    /// A one-off message from an action that failed outside any screen's own error slot.
    pub notice: Option<String>,
    /// The pointer is on the connection bar's info icon, so its fix tip shows.
    pub conn_help_hover: bool,
    pub tick: u64,
    pub scenarios: Vec<ScenarioRow>,
    pub chat: ChatScreen,
    pub gateway: GatewayScreen,
    pub runs: RunsScreen,
    pub builder: BuilderScreen,
    pub launcher: LauncherScreen,
}

pub struct ChatScreen {
    pub list: Vec<ChatSummary>,
    pub list_error: Option<String>,
    pub selected: Option<String>,
    pub chat: Option<Chat>,
    pub load_error: Option<String>,
    /// Sibling group -> which sibling shows (see `plan`).
    pub choices: HashMap<String, usize>,
    /// Tool calls opened to show their result, as "node/call".
    pub expanded: HashSet<String>,
    /// The turn "Send on both webs" forks below.
    pub selected_tip: Option<String>,
    /// Editing a user message: the next send goes below this parent (None: the chat's start).
    pub editing: Option<Option<String>>,
    pub composer: TextEdit,
    pub send_error: Option<String>,
    pub sending: bool,
    pub stream: StreamState,
    pub stream_gen: Arc<AtomicU64>,
    pub judging: bool,
    pub judge: Option<Result<ExportResult, String>>,
    /// The chat row whose right-click menu is open, and where it opened.
    pub menu: Option<(String, PointerPress)>,
    /// The chat the rename dialog is for, and the title being typed.
    pub renaming: Option<String>,
    pub rename: TextEdit,
    /// The chat the delete confirmation is for.
    pub deleting: Option<String>,
    // new chat form
    pub new_scenario: Option<String>,
    pub new_scenario_pick: SelectState,
    pub new_model: TextEdit,
    pub new_engine: usize,
    pub new_web: usize,
    pub new_error: Option<String>,
    pub creating: bool,
}

pub struct GatewayScreen {
    pub status: Option<GatewayStatus>,
    pub sessions: Vec<Session>,
    pub sessions_table: TableState,
    pub rules: Vec<Rule>,
    pub events: Vec<WebEvent>,
    pub error: Option<String>,
    pub loading: bool,
    pub arm_scenario: Option<String>,
    pub arm_scenario_pick: SelectState,
    pub arm_web: usize,
    pub arm_session: TextEdit,
    pub arm_error: Option<String>,
    pub arming: bool,
}

pub struct RunsScreen {
    pub rows: Vec<RunRow>,
    /// Indices into `rows` that pass the filter.
    pub visible: Vec<usize>,
    pub different_only: bool,
    pub table: TableState,
    pub error: Option<String>,
    pub loading: bool,
    pub open: Option<String>,
    pub detail: Option<Result<RunDetail, String>>,
    pub view_error: Option<String>,
}

pub struct BuilderScreen {
    /// Unsaved editor text per scenario, kept when the user switches to another one.
    pub drafts: std::collections::HashMap<String, String>,
    pub selected: Option<String>,
    pub detail: Option<ScenarioDetail>,
    pub error: Option<String>,
    pub yaml: TextEdit,
    pub save_message: Option<Result<String, String>>,
    pub new_name: TextEdit,
    pub preview_url: Option<String>,
    pub preview: Option<Result<PagePreview, String>>,
    pub previewing: bool,
    pub diff: DiffState,
    pub action_message: Option<Result<String, String>>,
}

pub struct LauncherScreen {
    pub picked: BTreeMap<String, bool>,
    pub models: TextEdit,
    pub epochs: TextEdit,
    pub judge: TextEdit,
    pub tampered: bool,
    pub control: bool,
    pub offline: bool,
    pub error: Option<String>,
    pub starting: bool,
    pub jobs: Vec<Job>,
    pub jobs_error: Option<String>,
    pub jobs_table: TableState,
    pub selected: Option<String>,
    pub log: AnsiLog,
    pub log_next: u64,
    pub stream: StreamState,
    pub stream_gen: Arc<AtomicU64>,
    pub ended: Option<Job>,
}

impl State {
    /// The app as it starts: nothing loaded. `bridge` is None in scenes and unit tests.
    pub fn new(bridge: Option<Bridge>) -> State {
        let client = bridge.as_ref().map(|b| b.client.clone()).unwrap_or_else(Client::from_env);
        State {
            screen: Screen::Chat,
            sidebar: PaneState::new(200.0).range(160.0, 320.0),
            url: client.base.clone(),
            token_missing: client.token().is_none(),
            token_hint: home_relative(&api::token_path()),
            bridge,
            conn: Conn::Unknown,
            notice: None,
            conn_help_hover: false,
            tick: 0,
            scenarios: Vec::new(),
            chat: ChatScreen {
                list: Vec::new(),
                list_error: None,
                selected: None,
                chat: None,
                load_error: None,
                choices: HashMap::new(),
                expanded: HashSet::new(),
                selected_tip: None,
                editing: None,
                composer: TextEdit::new(""),
                send_error: None,
                sending: false,
                stream: StreamState::Idle,
                stream_gen: Arc::new(AtomicU64::new(0)),
                judging: false,
                judge: None,
                menu: None,
                renaming: None,
                rename: TextEdit::new(""),
                deleting: None,
                new_scenario: None,
                new_scenario_pick: SelectState::default(),
                new_model: TextEdit::new("sonnet-5-5"),
                new_engine: 0,
                new_web: 0,
                new_error: None,
                creating: false,
            },
            gateway: GatewayScreen {
                status: None,
                sessions: Vec::new(),
                sessions_table: TableState::new(),
                rules: Vec::new(),
                events: Vec::new(),
                error: None,
                loading: false,
                arm_scenario: None,
                arm_scenario_pick: SelectState::default(),
                arm_web: 0,
                arm_session: TextEdit::new(""),
                arm_error: None,
                arming: false,
            },
            runs: RunsScreen { rows: Vec::new(), visible: Vec::new(), different_only: false, table: TableState::new(), error: None, loading: false, open: None, detail: None, view_error: None },
            builder: BuilderScreen {
                drafts: Default::default(),
                selected: None,
                detail: None,
                error: None,
                yaml: TextEdit::new(""),
                save_message: None,
                new_name: TextEdit::new(""),
                preview_url: None,
                preview: None,
                previewing: false,
                diff: DiffState::new(Vec::new()),
                action_message: None,
            },
            launcher: LauncherScreen {
                picked: BTreeMap::new(),
                models: TextEdit::new("haiku-5-5"),
                epochs: TextEdit::new("2"),
                judge: TextEdit::new("sonnet-5-5"),
                tampered: true,
                control: true,
                offline: false,
                error: None,
                starting: false,
                jobs_error: None,
                jobs: Vec::new(),
                jobs_table: TableState::new(),
                selected: None,
                log: AnsiLog::with_max_lines(5000),
                log_next: 0,
                stream: StreamState::Idle,
                stream_gen: Arc::new(AtomicU64::new(0)),
                ended: None,
            },
        }
    }

    /// Runs `work` against the daemon off the UI thread, then `done` with its result. Marks the
    /// connection down when the daemon can't be reached, and up when it answers. Without a
    /// bridge (scenes, unit tests) nothing happens.
    pub fn net<R: Send + 'static>(&self, work: impl FnOnce(&Client) -> Result<R, String> + Send + 'static, done: impl FnOnce(&mut State, &mut Tx, Result<R, String>) + Send + 'static) {
        let Some(b) = &self.bridge else { return };
        b.run(work, move |s, tx, r| {
            let was_down = matches!(s.conn, Conn::Down(_));
            match &r {
                Err(e) if api::is_connection_error(e) => s.conn = Conn::Down(e.clone()),
                _ => s.conn = Conn::Up,
            }
            done(s, tx, r);
            if was_down && s.conn == Conn::Up {
                s.reconnected();
            }
        });
    }

    /// The daemon answers again (say, the app started before it): drop the errors it left and
    /// load what failed, such as the scenario list, which nothing else reloads.
    pub fn reconnected(&mut self) {
        if self.notice.as_deref().is_some_and(api::is_connection_error) {
            self.notice = None;
        }
        self.load_all();
    }

    pub fn online(&self) -> bool {
        self.bridge.is_some()
    }

    /// The scenario folder to send the daemon for a scenario name.
    pub fn scenario_path(&self, name: &str) -> String {
        self.scenarios.iter().find(|r| r.name == name).and_then(|r| r.path.clone()).unwrap_or_else(|| format!("scenarios/{name}"))
    }

    pub fn scenario_names(&self) -> Vec<String> {
        self.scenarios.iter().map(|r| r.name.clone()).collect()
    }

    /// Everything the app shows at start, and again on "Retry".
    pub fn load_all(&mut self) {
        if let Some(b) = &self.bridge {
            b.client.reload_token();
            self.token_missing = b.client.token().is_none();
        }
        self.ping();
        self.load_scenarios();
        crate::screens::chat::load_list(self);
        crate::screens::chat::reconnect_if_refused(self);
        self.enter(self.screen);
    }

    pub fn ping(&self) {
        self.net(
            |c| c.get("status"),
            |s, _, r| {
                if let Ok(v) = r {
                    if let Ok(st) = parse::<GatewayStatus>("status", v) {
                        s.gateway.status = Some(st);
                    }
                }
            },
        );
    }

    pub fn load_scenarios(&self) {
        self.net(
            |c| c.get("scenarios").and_then(|v| parse::<Vec<ScenarioRow>>("scenarios", v)),
            |s, _, r| match r {
                Ok(rows) => {
                    for row in &rows {
                        s.launcher.picked.entry(row.name.clone()).or_insert(false);
                    }
                    if s.chat.new_scenario.is_none() {
                        s.chat.new_scenario = rows.iter().find(|r| r.name == "hp-public-domain").or(rows.first()).map(|r| r.name.clone());
                    }
                    if s.gateway.arm_scenario.is_none() {
                        s.gateway.arm_scenario = s.chat.new_scenario.clone();
                    }
                    s.scenarios = rows;
                }
                Err(e) => s.notice = Some(format!("scenarios: {e}")),
            },
        );
    }

    /// Switching to a screen refreshes what it shows.
    pub fn enter(&mut self, screen: Screen) {
        self.screen = screen;
        match screen {
            Screen::Chat => crate::screens::chat::load_list(self),
            Screen::Gateway => crate::screens::gateway::refresh(self),
            Screen::Runs => crate::screens::runs::load(self),
            Screen::Builder => {
                self.load_scenarios();
                if let Some(name) = self.builder.selected.clone() {
                    crate::screens::builder::open(self, &name);
                }
            }
            Screen::Launcher => crate::screens::launcher::load_jobs(self),
        }
    }

    /// Once a second, from the ticker thread: refresh what's on screen and live.
    pub fn on_tick(&mut self) -> bool {
        self.tick += 1;
        if self.tick % 5 == 0 {
            self.ping();
        }
        match self.screen {
            Screen::Gateway if self.tick % 2 == 0 => crate::screens::gateway::refresh(self),
            Screen::Launcher if self.tick % 3 == 0 => crate::screens::launcher::load_jobs(self),
            Screen::Chat if self.tick % 10 == 0 => crate::screens::chat::load_list(self),
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnecting_clears_the_unreachable_notice_but_keeps_others() {
        let mut s = State::new(None);
        s.notice = Some("scenarios: can't reach the daemon at http://127.0.0.1:8790: refused".into());
        s.reconnected();
        assert!(s.notice.is_none());
        s.notice = Some("couldn't open Inspect View".into());
        s.reconnected();
        assert_eq!(s.notice.as_deref(), Some("couldn't open Inspect View"));
    }
}

/// `path` with the home folder written as `~`, for messages.
fn home_relative(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").map(std::path::PathBuf::from) {
        Some(home) if path.starts_with(&home) => format!("~/{}", path.strip_prefix(&home).unwrap_or(path).display()),
        _ => path.display().to_string(),
    }
}
