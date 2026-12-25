//! The app's commands: what each is called, the keys that run it, whether it can run now and what
//! it does, said once for the palette, the shortcuts, and the buttons and tooltips that show keys.

use rune::{Chord, IntoPressHandler, Key, KeyEvent, KeyPlatform, Tx, TxHandler};

use crate::app;
use crate::backend::gateway::Phase;
use crate::screens::settings::Tab;
use crate::screens::{chat, connections, environments, run_sheet, runs, settings};
use crate::settings::Appearance;
use crate::shell;
use crate::state::{Screen, State};
use crate::ui::choice::Choice;
use crate::ui::palette;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Palette,
    Go(Screen),
    Sidebar,
    /// The item before the open one in its list, and the one after.
    Previous,
    Next,
    /// One level up the title band's trail.
    Up,
    NewChat,
    NewConnection,
    NewEnvironment,
    NewRun,
    /// Run…, Record and Save on the open environment.
    RunEnvironment,
    Record,
    Save,
    /// Run again… and Copy command on the open run.
    RunAgain,
    CopyCommand,
    /// Judge, Send, Cancel and Stop editing on the open chat.
    Judge,
    Send,
    CancelTurns,
    StopEditing,
    /// Pause, Resume or Retry, whichever the gateway's line offers.
    Gateway,
    Theme(Appearance),
    Settings(Tab),
    /// The Run sheet's Start.
    StartRun,
    OpenChat(String),
    OpenConnection(String),
    OpenEnvironment(String),
    OpenRun(String),
    /// The Run sheet on one environment.
    RunOn(String),
}

/// How long after a chord's first key its second still counts.
const CHORD_SECS: f64 = 1.0;

impl Command {
    /// What the palette and a tooltip call it.
    pub fn name(&self, s: &State) -> String {
        let open = || s.library.selected.clone().unwrap_or_default();
        match self {
            Command::Palette => "Search or jump".into(),
            Command::Go(screen) => format!("Go to {}", screen.title()),
            Command::Sidebar => if s.sidebar.is_open() { "Hide sidebar" } else { "Show sidebar" }.into(),
            Command::Previous => "Previous".into(),
            Command::Next => "Next".into(),
            Command::Up => "Back".into(),
            Command::NewChat => "New chat…".into(),
            Command::NewConnection => "New connection…".into(),
            Command::NewEnvironment => "New environment…".into(),
            Command::NewRun => "New run…".into(),
            Command::RunEnvironment => format!("Run {}…", open()),
            Command::Record => format!("Record {}", open()),
            Command::Save => format!("Save {}", open()),
            Command::RunAgain => "Run this again…".into(),
            Command::CopyCommand => "Copy command".into(),
            Command::Judge => "Judge every branch".into(),
            Command::Send => "Send".into(),
            Command::CancelTurns => "Cancel".into(),
            Command::StopEditing => "Stop editing".into(),
            Command::Gateway => match s.gw.phase {
                Phase::Running | Phase::Starting => "Pause gateway",
                Phase::Paused => "Resume gateway",
                Phase::Failed(_) => "Retry gateway",
            }
            .into(),
            Command::Theme(Appearance::System) => "Use the system theme".into(),
            Command::Theme(Appearance::Light) => "Switch to light theme".into(),
            Command::Theme(Appearance::Dark) => "Switch to dark theme".into(),
            Command::Settings(tab) => format!("Settings: {}", tab.label()),
            Command::StartRun => "Start".into(),
            Command::OpenChat(name) | Command::OpenConnection(name) | Command::OpenEnvironment(name) | Command::OpenRun(name) => name.clone(),
            Command::RunOn(name) => format!("Run {name}…"),
        }
    }

    /// Its keys as Rune spells a chord, a space between the strokes of a sequence.
    pub fn keys(&self) -> Option<&'static str> {
        Some(match self {
            Command::Palette => "mod+k",
            Command::Go(Screen::Chat) => "g c",
            Command::Go(Screen::Connections) => "g n",
            Command::Go(Screen::Environments) => "g e",
            Command::Go(Screen::Runs) => "g r",
            Command::Go(Screen::Settings) => "g s",
            Command::Go(Screen::About) => "g a",
            Command::Sidebar => "mod+shift+b",
            Command::Previous => "k",
            Command::Next => "j",
            Command::NewChat | Command::NewConnection | Command::NewEnvironment | Command::NewRun => "n",
            Command::RunEnvironment | Command::RunAgain => "r",
            Command::Save => "mod+s",
            Command::CopyCommand => "c",
            Command::Send => "enter",
            Command::Up | Command::CancelTurns | Command::StopEditing => "escape",
            Command::StartRun => "mod+enter",
            _ => return None,
        })
    }

    /// The keys as caps, spelt as the platform does.
    pub fn caps(&self) -> Vec<String> {
        self.keys().map(|keys| caps(keys, KeyPlatform::current() == KeyPlatform::Mac)).unwrap_or_default()
    }

    /// The keys as assistive technology reads them: "⌘S", "Ctrl+S", "G C".
    pub fn spoken(&self) -> Option<String> {
        let mac = KeyPlatform::current() == KeyPlatform::Mac;
        Some(self.keys()?.split(' ').map(|stroke| caps(stroke, mac).join(if mac { "" } else { "+" })).collect::<Vec<_>>().join(" "))
    }

    /// The caps where its keys run it in the window as it is: what a button or a row shows.
    pub fn shown_caps(&self, s: &State) -> Vec<String> {
        if keyed(s, self) { self.caps() } else { Vec::new() }
    }

    pub(crate) fn strokes(&self) -> Vec<Chord> {
        self.keys().into_iter().flat_map(|keys| keys.split(' ')).filter_map(|stroke| Chord::parse(stroke).ok()).collect()
    }

    /// Why it can't run now, `None` when it can.
    pub fn blocked(&self, s: &State) -> Option<String> {
        let no = |why: &str| Some(why.to_owned());
        match self {
            Command::Previous | Command::Next => {
                let by = if *self == Command::Next { 1 } else { -1 };
                match shell::crumbs(s).step {
                    None => no("Nothing is open"),
                    Some(step) if !step.ids.contains(&step.current) => no("The list doesn't show this one"),
                    Some(step) if step.to(by).is_none() => no(if by > 0 { "This is the last one" } else { "This is the first one" }),
                    Some(_) => None,
                }
            }
            Command::Up if !shell::has_open(s, s.screen) => no("Nothing is open"),
            Command::NewConnection if !s.gw.running() => no("The gateway isn't running"),
            Command::RunEnvironment => environments::run_blocked(s),
            Command::Record => environments::record_blocked(s),
            Command::Save => environments::save_blocked(s),
            Command::RunAgain if !runs::offers_again(s) => no("This run's environment or plan is gone"),
            Command::CopyCommand if runs::command(s).is_none() => no("This run has no command"),
            Command::Judge => chat::judge_blocked(s),
            Command::Send => chat::send_blocked(s),
            Command::CancelTurns if !chat::any_running(s) => no("No turn is running"),
            Command::StopEditing if s.chat.editing.is_none() => no("No message is being edited"),
            Command::Gateway if s.gw.phase == Phase::Starting => no("The gateway is starting"),
            Command::StartRun => run_sheet::start_blocked(s),
            _ => None,
        }
    }

    /// Does it, whatever [`Self::blocked`] says: a caller asks that first.
    pub fn run(&self, s: &mut State, tx: &mut Tx) {
        let on = |s: &mut State, screen: Screen| {
            if s.screen != screen {
                s.enter(screen);
            }
        };
        match self {
            Command::Palette => palette::toggle(s),
            Command::Go(screen) => shell::go(s, *screen),
            Command::Sidebar => s.sidebar.toggle(),
            Command::Previous | Command::Next => {
                let by = if *self == Command::Next { 1 } else { -1 };
                if let Some(step) = shell::crumbs(s).step
                    && let Some(id) = step.to(by)
                {
                    (step.open)(s, id);
                }
            }
            Command::Up => {
                if s.screen == Screen::Connections && connections::in_conversation(s) {
                    connections::leave_conversation(s);
                } else {
                    shell::go(s, s.screen);
                }
            }
            Command::NewChat => {
                on(s, Screen::Chat);
                chat::open_new(s);
            }
            Command::NewConnection => {
                on(s, Screen::Connections);
                connections::open_new(s);
            }
            Command::NewEnvironment => {
                on(s, Screen::Environments);
                environments::open_new(s);
            }
            Command::NewRun => run_sheet::open(s, None),
            Command::RunEnvironment => environments::on_saved(s, environments::DiskAction::Run),
            Command::Record => environments::on_saved(s, environments::DiskAction::Record),
            Command::Save => environments::save(s, None),
            Command::RunAgain => runs::run_again_open(s),
            Command::CopyCommand => {
                if let Some(command) = runs::command(s) {
                    tx.copy(command);
                }
            }
            Command::Judge => chat::judge(s),
            Command::Send => chat::send(s),
            Command::CancelTurns => chat::cancel_running(s),
            Command::StopEditing => chat::stop_editing(s),
            Command::Gateway => match s.gw.phase {
                Phase::Running => shell::pause_gateway(s),
                Phase::Paused | Phase::Failed(_) => app::resume_gateway(s),
                Phase::Starting => {}
            },
            Command::Theme(appearance) => settings::set_appearance(s, tx, *appearance),
            Command::Settings(tab) => settings::open(s, *tab),
            Command::StartRun => run_sheet::start(s),
            Command::OpenChat(id) => {
                on(s, Screen::Chat);
                chat::select(s, id);
            }
            Command::OpenConnection(name) => {
                on(s, Screen::Connections);
                connections::select(s, name);
            }
            Command::OpenEnvironment(name) => {
                on(s, Screen::Environments);
                environments::open(s, name);
            }
            Command::OpenRun(id) => {
                on(s, Screen::Runs);
                runs::open_id(s, id);
            }
            Command::RunOn(name) => environments::run_on(s, name),
        }
    }

    /// A button's press: the command, where it can run.
    pub fn press(&self) -> TxHandler {
        let command = self.clone();
        (move |s: &mut State, tx: &mut Tx| {
            if command.blocked(s).is_none() {
                command.run(s, tx);
            }
        })
        .into_tx_handler()
    }

    /// Whether keys reach it from `place`.
    fn at(&self, place: Place) -> bool {
        match place {
            Place::Shell => *self != Command::StartRun,
            Place::Sheet => *self == Command::StartRun,
            Place::Float => false,
        }
    }

    /// Return in the composer and the kit's own sidebar chord are heard where they always were;
    /// the command only names their keys.
    fn heard_elsewhere(&self) -> bool {
        matches!(self, Command::Send | Command::Sidebar)
    }
}

fn caps(keys: &str, mac: bool) -> Vec<String> {
    let cap = |part: &str| match part {
        "mod" => if mac { "⌘" } else { "Ctrl" }.to_owned(),
        "shift" => if mac { "⇧" } else { "Shift" }.to_owned(),
        "enter" => "↵".to_owned(),
        "escape" => "Esc".to_owned(),
        key => key.to_uppercase(),
    };
    let stroke = |stroke: &str| {
        let mut parts: Vec<&str> = stroke.split('+').collect();
        if mac {
            // A Mac writes Shift before Command: ⇧⌘B.
            parts.sort_by_key(|part| match *part {
                "shift" => 0,
                "mod" => 1,
                _ => 2,
            });
        }
        parts.into_iter().map(cap).collect::<Vec<_>>()
    };
    keys.split(' ').flat_map(stroke).collect()
}

/// The commands keys can reach in the window as it is: those whose buttons it shows. Where two
/// share a key the first has it, so a screen's own come before the window's.
pub fn reach(s: &State) -> Vec<Command> {
    let mut all = vec![Command::Palette];
    if s.run_sheet.open {
        all.push(Command::StartRun);
    }
    match s.screen {
        Screen::Chat => {
            if s.chat.chat.is_some() {
                if s.chat.editing.is_some() {
                    all.push(Command::StopEditing);
                }
                if chat::any_running(s) {
                    all.push(Command::CancelTurns);
                }
                all.push(Command::Send);
            }
            all.push(Command::NewChat);
        }
        Screen::Connections => all.push(Command::NewConnection),
        Screen::Environments => {
            if environments::editing(s).is_some() {
                if environments::offers_run(s) {
                    all.push(Command::RunEnvironment);
                }
                if environments::source_shown(s) {
                    all.push(Command::Save);
                }
            }
            all.push(Command::NewEnvironment);
        }
        Screen::Runs => {
            if runs::page_open(s) {
                if runs::offers_again(s) {
                    all.push(Command::RunAgain);
                }
                if runs::command(s).is_some() {
                    all.push(Command::CopyCommand);
                }
            }
            all.push(Command::NewRun);
        }
        Screen::Settings | Screen::About => {}
    }
    all.extend([Command::Up, Command::Previous, Command::Next, Command::Sidebar]);
    all.extend(Screen::ALL.map(Command::Go));
    all
}

/// Whether `command`'s keys run it in the window as it is: it is in reach and nothing before it
/// has the same keys.
pub fn keyed(s: &State, command: &Command) -> bool {
    let Some(keys) = command.keys() else { return false };
    reach(s).iter().find(|c| c.keys() == Some(keys)) == Some(command)
}

/// Where the keyboard is: on the window's own surface, in the Run sheet, or in another float (a
/// dialog, a menu, a select's list), which takes every key itself.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Shell,
    Sheet,
    Float,
}

fn place(s: &State, tx: &Tx) -> Place {
    // A float takes focus as it opens, so focus outside the shell is focus in one.
    let unfocused = tx.focused().is_none();
    if s.menu.is_some() {
        Place::Float
    } else if s.run_sheet.open {
        if unfocused || tx.focus_within("run-sheet-layer") { Place::Sheet } else { Place::Float }
    } else if unfocused || tx.focus_within("shell") {
        Place::Shell
    } else {
        Place::Float
    }
}

/// Every key going down, before whatever has focus hears it (`App::on_key_capture`): a shortcut
/// runs here, so a list's type-to-select and a control's own keys never take a bound key first.
/// Rune's `Keymap` isn't used: its bindings run either before a focused field's typing or after
/// a focus group's type-to-select, and across a dialog's boundary.
pub fn capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, Key::Modifier { .. }) {
        return false;
    }
    if s.palette.is_some() {
        return palette::key(s, ev, tx);
    }
    let typing = tx.text_focused();
    let began = s.chord.take().filter(|(at, _)| !typing && tx.clock() - at < CHORD_SECS).map(|(_, first)| first);
    let place = place(s, tx);
    let live: Vec<(Vec<Chord>, Command)> = reach(s).into_iter().filter(|c| c.at(place) && !c.heard_elsewhere()).map(|c| (c.strokes(), c)).collect();
    if let Some(first) = began {
        let second = live.iter().find(|(strokes, _)| matches!(strokes.as_slice(), [a, b] if *a == first && b.matches_tx(ev, tx)));
        if let Some((_, command)) = second {
            if command.blocked(s).is_none() {
                command.run(s, tx);
            }
            return true;
        }
        // A sequence's second key that finishes nothing is spent, as a mistyped chord is.
        if matches!(ev.key, Key::Text(_)) {
            return true;
        }
    }
    for (strokes, command) in &live {
        let Some(first) = strokes.first() else { continue };
        if !first.matches_tx(ev, tx) || (typing && rune::types_character(*first)) {
            continue;
        }
        if strokes.len() > 1 {
            s.chord = Some((tx.clock(), *first));
            return true;
        }
        if command.keys() == Some("escape") {
            // In the composer Escape stops the edit or the turns before the field gives up focus;
            // anywhere else it waits until nothing nearer the focus took it (`late`).
            if tx.focus_within("composer") && command.blocked(s).is_none() && *command != Command::Up {
                command.run(s, tx);
                return true;
            }
            continue;
        }
        if command.blocked(s).is_none() {
            command.run(s, tx);
        }
        return true;
    }
    false
}

/// Escape once nothing with focus took it (`AppSpec::on_key`): the first of the commands on it
/// that can run.
pub fn late(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape || s.palette.is_some() || place(s, tx) != Place::Shell {
        return false;
    }
    let Some(command) = reach(s).into_iter().find(|c| c.keys() == Some("escape") && c.blocked(s).is_none()) else { return false };
    command.run(s, tx);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_are_spelt_for_the_platform() {
        assert_eq!(caps("mod+k", true), ["⌘", "K"]);
        assert_eq!(caps("mod+k", false), ["Ctrl", "K"]);
        assert_eq!(caps("mod+shift+b", true), ["⇧", "⌘", "B"]);
        assert_eq!(caps("mod+shift+b", false), ["Ctrl", "Shift", "B"]);
        assert_eq!(caps("g c", true), ["G", "C"]);
        assert_eq!(caps("mod+enter", false), ["Ctrl", "↵"]);
        assert_eq!(caps("escape", true), ["Esc"]);
    }

    #[test]
    fn every_key_parses_and_a_sequence_can_finish() {
        let mut all: Vec<Command> = Vec::new();
        for (_, seed) in crate::scenes::SCENES {
            let mut s = State::new(None);
            seed(&mut s);
            all.extend(reach(&s));
        }
        for shown_with_something_open in [Command::Send, Command::StopEditing, Command::CancelTurns, Command::RunEnvironment, Command::Save, Command::RunAgain, Command::CopyCommand, Command::StartRun]
        {
            assert!(all.contains(&shown_with_something_open), "no scene shows {shown_with_something_open:?}");
        }
        for command in &all {
            let keys = command.keys().unwrap_or_else(|| panic!("{command:?} is in reach with no keys"));
            assert_eq!(command.strokes().len(), keys.split(' ').count(), "{keys}");
        }
        // A sequence's first key is no command's whole key, or the sequence could never finish.
        for command in &all {
            if let [first, _] = command.strokes().as_slice() {
                assert!(!all.iter().any(|c| c.strokes().as_slice() == [*first]), "{command:?}");
            }
        }
    }
}
