//! What a settings change changes: which part of the engine each setting reaches, when that part
//! can follow ([`plan`]), and what became of it ([`Outcome`]).
//!
//! The engine plans against the [`Resolved`] each part runs on, not the settings as last saved:
//! a part whose reaction is put off keeps what it still runs on, so a later change plans it
//! again on the latest settings, and one that undoes the first leaves nothing to do.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use mirage_core::SearchProvider;
use mirage_gateway::home::{default_openai_upstream, default_upstream};
use mirage_gateway::upstream::OpenAiUpstream;

use super::LOGIN_ITEMS;
use super::gateway::{GatewayFailure, Phase};
use crate::settings::Settings;

/// A recorded web and whether what it lacks is fetched live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Web {
    pub snapshots: PathBuf,
    pub record: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    pub port: u16,
    pub proxy_port: Option<u16>,
    /// The custom URL, else the endpoint the shell's credentials are for.
    pub upstream: String,
    /// Where OpenAI API requests with an API key go on to: the custom URL, else the shell's
    /// `OPENAI_BASE_URL`. A ChatGPT sign-in's go to chatgpt.com either way. `None`, with
    /// neither, is OpenAI's own hosts, picked by each request's sign-in.
    pub openai_upstream: Option<OpenAiUpstream>,
    pub web: Web,
}

/// The settings as the engine acts on them, one field per [`Reaction`]. Settings that resolve
/// alike are the same to the engine, except the OpenAI upstream: the status reports whether it
/// was chosen or the shell's ([`OpenAiUpstream`]), so that alone restarts the gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub open_at_login: bool,
    pub search: SearchProvider,
    pub environments: PathBuf,
    pub logs: PathBuf,
    /// The web a preview, a run or a recording reads, each from when it starts.
    pub web: Web,
    /// The web the chat service's turns read.
    pub chats: Web,
    pub gateway: Served,
}

impl Resolved {
    pub fn of(settings: &Settings, repo: Option<&Path>, home: &Path, env: &HashMap<String, String>) -> Resolved {
        let folders = settings.folders(repo, home);
        let web = Web { snapshots: folders.snapshots, record: settings.web.record };
        let port = settings.gateway.port;
        let custom = |url: &str| Some(url.trim().trim_end_matches('/')).filter(|url| !url.is_empty()).map(str::to_owned);
        let upstream = custom(&settings.gateway.upstream).unwrap_or_else(|| default_upstream(env, port));
        let openai_upstream = custom(&settings.gateway.openai_upstream).map(|url| OpenAiUpstream::chosen(&url)).or_else(|| default_openai_upstream(env, port));
        Resolved {
            open_at_login: settings.general.open_at_login,
            search: settings.web.search,
            environments: folders.environments,
            logs: folders.logs,
            web: web.clone(),
            chats: web.clone(),
            gateway: Served { port, proxy_port: (settings.gateway.proxy_port != 0).then_some(settings.gateway.proxy_port), upstream, openai_upstream, web },
        }
    }

    pub fn follow(&mut self, reaction: Reaction, new: &Resolved) {
        match reaction {
            Reaction::LoginItem => self.open_at_login = new.open_at_login,
            Reaction::Search => self.search = new.search,
            Reaction::Library => self.environments.clone_from(&new.environments),
            Reaction::Runs => self.logs.clone_from(&new.logs),
            Reaction::Web => self.web.clone_from(&new.web),
            Reaction::Chats => self.chats.clone_from(&new.chats),
            Reaction::Gateway => self.gateway.clone_from(&new.gateway),
        }
    }
}

/// One part of the engine following a settings change, in the order the engine does them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    LoginItem,
    Search,
    Library,
    Runs,
    Web,
    /// The chat service is replaced by one on another snapshot folder or web mode.
    Chats,
    Gateway,
}

impl Reaction {
    pub const ALL: [Reaction; 7] = [Reaction::LoginItem, Reaction::Search, Reaction::Library, Reaction::Runs, Reaction::Web, Reaction::Chats, Reaction::Gateway];

    fn asked_for(self, old: &Resolved, new: &Resolved) -> bool {
        match self {
            Reaction::LoginItem => old.open_at_login != new.open_at_login,
            Reaction::Search => old.search != new.search,
            Reaction::Library => old.environments != new.environments,
            Reaction::Runs => old.logs != new.logs,
            Reaction::Web => old.web != new.web,
            Reaction::Chats => old.chats != new.chats,
            Reaction::Gateway => old.gateway != new.gateway,
        }
    }

    fn when(self, phase: &Phase, busy: bool) -> When {
        match self {
            // A turn keeps the service it started on, so the new one waits for the last to end.
            Reaction::Chats if busy => When::OnceIdle,
            // The engine hasn't brought the gateway up yet: it is waiting for the login shell's
            // environment, which can name the upstream, and starts or pauses the gateway on the
            // settings as they are once it has it.
            Reaction::Gateway if *phase == Phase::Starting => When::AtStart,
            // Resume starts it on the settings as they are then.
            Reaction::Gateway if *phase == Phase::Paused => When::OnResume,
            // Claude Code and Codex turns run through the gateway.
            Reaction::Gateway if busy => When::OnceIdle,
            _ => When::Now,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Now,
    OnceIdle,
    OnResume,
    /// When the engine finishes starting, which starts the gateway or leaves it paused.
    AtStart,
}

/// `busy`: chat turns are running in this app.
pub fn plan(old: &Resolved, new: &Resolved, phase: &Phase, busy: bool) -> Vec<(Reaction, When)> {
    Reaction::ALL.into_iter().filter(|reaction| reaction.asked_for(old, new)).map(|reaction| (reaction, reaction.when(phase, busy))).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Done,
    /// Put off until the chat turns this app is running finish; it lands by itself then.
    PutOff,
    WaitingForResume,
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Gateway(GatewayFailure),
    /// The OS holds the login item until the person allows it in its own settings.
    LoginItemNeedsApproval,
    LoginItemRefused(String),
}

/// Each reaction a settings change asked for, in the order done, with what became of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome(Vec<(Reaction, Status)>);

impl<const N: usize> From<[(Reaction, Status); N]> for Outcome {
    fn from(reactions: [(Reaction, Status); N]) -> Self {
        Outcome(reactions.into())
    }
}

impl Outcome {
    pub fn of(&self, reaction: Reaction) -> Option<&Status> {
        self.0.iter().find(|(r, _)| *r == reaction).map(|(_, status)| status)
    }

    pub fn asked_for(&self, reaction: Reaction) -> bool {
        self.of(reaction).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn put_off(&self) -> bool {
        self.0.iter().any(|(_, status)| *status == Status::PutOff)
    }

    /// Whether any reaction is anything but still put off.
    pub fn landed(&self) -> bool {
        self.0.iter().any(|(_, status)| *status != Status::PutOff)
    }

    pub fn set(&mut self, reaction: Reaction, status: Status) {
        match self.0.iter_mut().find(|(r, _)| *r == reaction) {
            Some(entry) => entry.1 = status,
            None => self.0.push((reaction, status)),
        }
    }

    pub fn land(&mut self, later: &Outcome) {
        for (reaction, status) in &later.0 {
            self.set(*reaction, status.clone());
        }
    }

    /// What needs the person's attention, in sentences: a done reaction needs none, since the
    /// screens show it.
    pub fn message(&self) -> String {
        let notes: Vec<String> = self.0.iter().filter_map(|(reaction, status)| note(*reaction, status)).collect();
        notes.join(" ")
    }
}

fn note(reaction: Reaction, status: &Status) -> Option<String> {
    Some(match (reaction, status) {
        (Reaction::Chats, Status::PutOff) => "Chats switch to the new web once their running turns finish.".into(),
        (Reaction::Gateway, Status::PutOff) => "The gateway restarts on the new settings once running chat turns finish.".into(),
        (Reaction::Gateway, Status::WaitingForResume) => "The gateway is paused; Resume starts it on the new settings.".into(),
        (_, Status::Failed(Failure::Gateway(why))) => format!("The gateway didn't restart: {why}."),
        (_, Status::Failed(Failure::LoginItemNeedsApproval)) => format!("Allow Mirage in {LOGIN_ITEMS} to finish."),
        (_, Status::Failed(Failure::LoginItemRefused(why))) if cfg!(target_os = "macos") => format!("Open at login: {why} (it works from the bundled Mirage.app)"),
        (_, Status::Failed(Failure::LoginItemRefused(why))) => format!("Open at login: {why}"),
        (_, Status::Done | Status::PutOff | Status::WaitingForResume) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::OnClose;

    const HOME: &str = "/home/me/.mirage";
    const REPO: &str = "/src/mirage";
    const SHELL: &str = "http://127.0.0.1:4141";
    const OPENAI_SHELL: &str = "http://127.0.0.1:4000/v1";

    fn resolved(settings: &Settings) -> Resolved {
        let env = HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), SHELL.to_owned()), ("OPENAI_BASE_URL".to_owned(), OPENAI_SHELL.to_owned())]);
        Resolved::of(settings, Some(Path::new(REPO)), Path::new(HOME), &env)
    }

    type Change = fn(&mut Settings);

    fn asks(change: Change, phase: &Phase, busy: bool) -> Vec<(Reaction, When)> {
        let old = Settings::default();
        let mut new = old.clone();
        change(&mut new);
        plan(&resolved(&old), &resolved(&new), phase, busy)
    }

    fn failed() -> Phase {
        Phase::Failed(GatewayFailure::PortInUse(8790))
    }

    fn every_phase() -> [Phase; 4] {
        [Phase::Starting, Phase::Running, Phase::Paused, failed()]
    }

    #[test]
    fn settings_the_engine_only_saves_ask_for_nothing() {
        let saved_only: [Change; 7] = [
            |s| s.general.appearance = crate::settings::Appearance::Dark,
            |s| s.general.on_close = OnClose::Quit,
            |s| s.general.dock_while_closed = true,
            |s| s.gateway.start_on_open = false,
            |s| s.evals.judge = "haiku-5-5".into(),
            |s| s.evals.epochs = 5,
            |s| s.evals.max_connections = 2,
        ];
        for (n, change) in saved_only.into_iter().enumerate() {
            for phase in every_phase() {
                for busy in [false, true] {
                    assert_eq!(asks(change, &phase, busy), [], "setting {n}, {phase:?}, busy {busy}");
                }
            }
        }
        assert_eq!(asks(|_| {}, &Phase::Running, true), [], "and no change asks for nothing");
    }

    /// Nothing running holds what these replace.
    #[test]
    fn the_login_item_search_library_and_log_folder_follow_at_once() {
        let rows: [(Change, Reaction); 4] = [
            (|s| s.general.open_at_login = true, Reaction::LoginItem),
            (|s| s.web.search = SearchProvider::Brave, Reaction::Search),
            (|s| s.folders.environments = "/elsewhere/environments".into(), Reaction::Library),
            (|s| s.folders.logs = "/elsewhere/logs".into(), Reaction::Runs),
        ];
        for (change, reaction) in rows {
            for phase in every_phase() {
                for busy in [false, true] {
                    assert_eq!(asks(change, &phase, busy), [(reaction, When::Now)], "{reaction:?}, {phase:?}, busy {busy}");
                }
            }
        }
    }

    #[test]
    fn a_new_web_waits_for_running_turns_and_for_resume() {
        use Reaction::{Chats, Gateway, Web};
        use When::{AtStart, Now, OnResume, OnceIdle};
        let webs: [Change; 2] = [|s| s.folders.snapshots = "/elsewhere/snapshots".into(), |s| s.web.record = false];
        for change in webs {
            for up in [Phase::Running, failed()] {
                assert_eq!(asks(change, &up, false), [(Web, Now), (Chats, Now), (Gateway, Now)], "{up:?}, idle");
                assert_eq!(asks(change, &up, true), [(Web, Now), (Chats, OnceIdle), (Gateway, OnceIdle)], "{up:?}, busy");
            }
            for (held, when) in [(Phase::Paused, OnResume), (Phase::Starting, AtStart)] {
                assert_eq!(asks(change, &held, false), [(Web, Now), (Chats, Now), (Gateway, when)], "{held:?}, idle");
                assert_eq!(asks(change, &held, true), [(Web, Now), (Chats, OnceIdle), (Gateway, when)], "{held:?}, busy");
            }
        }
    }

    /// Paused and starting win whatever chats run: no turn runs through a gateway that isn't up.
    #[test]
    fn the_gateways_ports_and_upstreams_restart_it_alone() {
        use When::{AtStart, Now, OnResume, OnceIdle};
        let gateway: [Change; 5] = [
            |s| s.gateway.port = 9000,
            |s| s.gateway.proxy_port = 9001,
            |s| s.gateway.proxy_port = 0,
            |s| s.gateway.upstream = "https://api.anthropic.com".into(),
            |s| s.gateway.openai_upstream = "https://api.openai.com/v1".into(),
        ];
        for (n, change) in gateway.into_iter().enumerate() {
            for up in [Phase::Running, failed()] {
                assert_eq!(asks(change, &up, false), [(Reaction::Gateway, Now)], "setting {n}, {up:?}, idle");
                assert_eq!(asks(change, &up, true), [(Reaction::Gateway, OnceIdle)], "setting {n}, {up:?}, busy");
            }
            for busy in [false, true] {
                assert_eq!(asks(change, &Phase::Paused, busy), [(Reaction::Gateway, OnResume)], "setting {n}, paused, busy {busy}");
                assert_eq!(asks(change, &Phase::Starting, busy), [(Reaction::Gateway, AtStart)], "setting {n}, starting, busy {busy}");
            }
        }
    }

    /// Comparing the fields' text would read the default folder typed into an empty field as a
    /// move, and close the open run.
    #[test]
    fn a_setting_that_resolves_to_what_it_was_asks_for_nothing() {
        let home = std::env::home_dir().expect("a home folder").join("mirage-logs").display().to_string();
        let same: [(&str, Change); 8] = [
            ("the default log folder, typed", |s| s.folders.logs = format!("{REPO}/logs")),
            ("the default log folder, relative", |s| s.folders.logs = "logs".into()),
            ("the default snapshot folder, typed", |s| s.folders.snapshots = format!("{REPO}/snapshots")),
            ("the default library, typed", |s| s.folders.environments = format!("{HOME}/environments")),
            ("spaces around a folder", |s| s.folders.logs = format!("  {REPO}/logs ")),
            ("the shell's upstream, as a custom URL", |s| s.gateway.upstream = format!("{SHELL}/")),
            ("a blank OpenAI upstream", |s| s.gateway.openai_upstream = "  ".into()),
            ("no change", |_| {}),
        ];
        for (what, change) in same {
            for phase in every_phase() {
                assert_eq!(asks(change, &phase, true), [], "{what}, {phase:?}");
            }
        }
        let mut tilde = Settings::default();
        tilde.folders.logs = "~/mirage-logs".into();
        let mut absolute = Settings::default();
        absolute.folders.logs = home;
        assert_eq!(plan(&resolved(&tilde), &resolved(&absolute), &Phase::Running, false), []);
    }

    #[test]
    fn the_upstream_resolves_to_where_requests_go() {
        let mut s = Settings::default();
        assert_eq!(resolved(&s).gateway.upstream, SHELL);
        s.gateway.upstream = " https://example.test/v1/ ".into();
        assert_eq!(resolved(&s).gateway.upstream, "https://example.test/v1");
        let own = HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), "http://127.0.0.1:8790".to_owned())]);
        let looped = Resolved::of(&Settings::default(), None, Path::new(HOME), &own);
        assert_eq!(looped.gateway.upstream, "https://api.anthropic.com", "the shell points at the gateway's own port");
        assert_eq!((looped.gateway.port, looped.gateway.proxy_port), (8790, Some(8791)));
        assert_eq!(looped.logs, Path::new(HOME).join("logs"), "with no checkout, folders are in the home");
        s.gateway.proxy_port = 0;
        assert_eq!(resolved(&s).gateway.proxy_port, None, "0 is no proxy");
    }

    #[test]
    fn the_openai_upstream_is_the_custom_url_else_the_shells_else_none() {
        let mut s = Settings::default();
        assert_eq!(resolved(&s).gateway.openai_upstream, Some(OpenAiUpstream::shell(OPENAI_SHELL)), "the shell's OPENAI_BASE_URL, for API keys only");
        s.gateway.openai_upstream = " https://example.test/openai/v1/ ".into();
        assert_eq!(resolved(&s).gateway.openai_upstream, Some(OpenAiUpstream::chosen("https://example.test/openai/v1")), "a custom URL wins, less its trailing slash");
        let mut typed = Settings::default();
        typed.gateway.openai_upstream = format!(" {OPENAI_SHELL}/ ");
        assert_eq!(resolved(&typed).gateway.openai_upstream, Some(OpenAiUpstream::chosen(OPENAI_SHELL)));
        assert_eq!(plan(&resolved(&Settings::default()), &resolved(&typed), &Phase::Running, false), [(Reaction::Gateway, When::Now)]);
        assert_eq!(resolved(&s).gateway.upstream, SHELL, "and leaves Anthropic's alone");
        let none = Resolved::of(&Settings::default(), Some(Path::new(REPO)), Path::new(HOME), &HashMap::new());
        assert_eq!(none.gateway.openai_upstream, None, "OpenAI's own hosts");
        // A shell set up by `mirage gateway env --client codex` names this gateway: passed over.
        let own = HashMap::from([("OPENAI_BASE_URL".to_owned(), "http://127.0.0.1:8790/c/research/openai/v1".to_owned())]);
        assert_eq!(Resolved::of(&Settings::default(), None, Path::new(HOME), &own).gateway.openai_upstream, None);
        let custom = resolved(&s);
        assert_eq!(plan(&custom, &resolved(&Settings::default()), &Phase::Running, false), [(Reaction::Gateway, When::Now)]);
        assert_eq!(plan(&none, &resolved(&Settings::default()), &Phase::Paused, false), [(Reaction::Gateway, When::OnResume)]);
    }

    #[test]
    fn a_change_made_while_another_is_put_off_composes() {
        use Reaction::{Chats, Gateway, Web};
        use When::{Now, OnceIdle};
        let first = Settings::default();
        let mut second = first.clone();
        second.folders.snapshots = "/second".into();
        let mut third = second.clone();
        third.folders.snapshots = "/third".into();
        third.gateway.port = 9000;

        let mut runs_on = resolved(&first);
        let asked = plan(&runs_on, &resolved(&second), &Phase::Running, true);
        assert_eq!(asked, [(Web, Now), (Chats, OnceIdle), (Gateway, OnceIdle)]);
        runs_on.follow(Web, &resolved(&second));

        let asked = plan(&runs_on, &resolved(&third), &Phase::Running, true);
        assert_eq!(asked, [(Web, Now), (Chats, OnceIdle), (Gateway, OnceIdle)]);
        runs_on.follow(Web, &resolved(&third));

        let asked = plan(&runs_on, &resolved(&third), &Phase::Running, false);
        assert_eq!(asked, [(Chats, Now), (Gateway, Now)]);
        for (reaction, _) in asked {
            runs_on.follow(reaction, &resolved(&third));
        }
        assert_eq!(runs_on, resolved(&third));
        assert_eq!(plan(&runs_on, &resolved(&third), &Phase::Running, false), [], "nothing is done twice");

        let mut runs_on = resolved(&first);
        runs_on.follow(Web, &resolved(&second));
        runs_on.follow(Web, &resolved(&first));
        assert_eq!(plan(&runs_on, &resolved(&first), &Phase::Running, false), []);
    }

    #[test]
    fn the_message_says_what_needs_attention_and_nothing_for_what_is_done() {
        use Reaction::{Chats, Gateway, Library, LoginItem, Runs, Search, Web};
        let done =
            Outcome::from([(LoginItem, Status::Done), (Search, Status::Done), (Library, Status::Done), (Runs, Status::Done), (Web, Status::Done), (Chats, Status::Done), (Gateway, Status::Done)]);
        assert_eq!(done.message(), "");
        assert_eq!(Outcome::default().message(), "");
        let says = |reaction, status| Outcome::from([(reaction, status)]).message();
        assert_eq!(says(Chats, Status::PutOff), "Chats switch to the new web once their running turns finish.");
        assert_eq!(says(Gateway, Status::PutOff), "The gateway restarts on the new settings once running chat turns finish.");
        assert_eq!(says(Gateway, Status::WaitingForResume), "The gateway is paused; Resume starts it on the new settings.");
        assert_eq!(says(Gateway, Status::Failed(Failure::Gateway(GatewayFailure::PortInUse(8790)))), "The gateway didn't restart: port 8790 is in use.");
        assert_eq!(
            says(Gateway, Status::Failed(Failure::Gateway(GatewayFailure::Other("can't listen on 127.0.0.1:80: Permission denied (os error 13)".into())))),
            "The gateway didn't restart: can't listen on 127.0.0.1:80: Permission denied (os error 13)."
        );
        let settings = if cfg!(windows) { "Settings › Apps › Startup" } else { "System Settings › General › Login Items" };
        assert_eq!(says(LoginItem, Status::Failed(Failure::LoginItemNeedsApproval)), format!("Allow Mirage in {settings} to finish."));
        let refused = says(LoginItem, Status::Failed(Failure::LoginItemRefused("no bundle".into())));
        assert_eq!(refused, if cfg!(target_os = "macos") { "Open at login: no bundle (it works from the bundled Mirage.app)" } else { "Open at login: no bundle" });
        let both = Outcome::from([(LoginItem, Status::Failed(Failure::LoginItemNeedsApproval)), (Web, Status::Done), (Chats, Status::PutOff), (Gateway, Status::WaitingForResume)]);
        assert_eq!(
            both.message(),
            format!("Allow Mirage in {settings} to finish. Chats switch to the new web once their running turns finish. The gateway is paused; Resume starts it on the new settings.")
        );
    }

    #[test]
    fn what_lands_later_replaces_what_was_put_off() {
        use Reaction::{Chats, Gateway, LoginItem};
        let mut outcome = Outcome::from([(LoginItem, Status::Failed(Failure::LoginItemNeedsApproval)), (Chats, Status::PutOff), (Gateway, Status::PutOff)]);
        assert!(outcome.put_off() && outcome.landed() && !outcome.is_empty());
        assert_eq!((outcome.of(Chats), outcome.of(Reaction::Runs)), (Some(&Status::PutOff), None));
        assert!(outcome.asked_for(Gateway) && !outcome.asked_for(Reaction::Library));
        let later = Outcome::from([(Chats, Status::Done), (Gateway, Status::Failed(Failure::Gateway(GatewayFailure::PortInUse(9000))))]);
        outcome.land(&later);
        assert_eq!(
            outcome,
            Outcome::from([(LoginItem, Status::Failed(Failure::LoginItemNeedsApproval)), (Chats, Status::Done), (Gateway, Status::Failed(Failure::Gateway(GatewayFailure::PortInUse(9000))))])
        );
        assert!(!outcome.put_off());
        let waiting = Outcome::from([(Chats, Status::PutOff), (Gateway, Status::PutOff)]);
        assert!(waiting.put_off() && !waiting.landed(), "all of it is still put off");
        assert!(!Outcome::default().put_off() && !Outcome::default().landed());
    }
}
