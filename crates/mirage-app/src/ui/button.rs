//! The buttons. Each is a kit `Button` ready for its key and handler, so a screen never picks a
//! variant or a skin itself; one that runs a command takes its press, whether it can be pressed
//! and its keycap from the command.

use rune::{El, Icon};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit};

use crate::commands::Command;
use crate::state::State;

/// No fill until the pointer is on it: most actions.
pub fn plain(label: impl Into<String>) -> Button {
    Button::new(label).variant(ButtonVariant::Ghost)
}

/// On the selected fill: an action that should read as a button at rest.
pub fn secondary(label: impl Into<String>) -> Button {
    Button::new(label).variant(ButtonVariant::Neutral)
}

/// The filled one: a screen's or dialog's main action, one in view at a time.
pub fn primary(label: impl Into<String>) -> Button {
    Button::new(label).variant(ButtonVariant::Contrast).skin_with(|skin| skin.sheen(None))
}

/// Plain in muted text: Cancel, Dismiss, an action that only puts something away.
pub fn quiet(label: impl Into<String>) -> Button {
    Button::new(label).variant(ButtonVariant::GhostMuted)
}

/// Filled in the bad colour: deleting data, and nothing else.
pub fn danger(k: &Kit, label: impl Into<String>) -> Button {
    let (fill, ink) = (k.c.danger.icon, k.c.bg_base);
    // The kit's hover and pressed overlays are the primary fill's: opaque white in the dark theme.
    Button::new(label).variant(ButtonVariant::Contrast).skin_with(move |skin| rune_kit::ButtonSkin {
        hover: rune::Color::WHITE.alpha(0.12),
        pressed: rune::Color::BLACK.alpha(0.1),
        ..skin.sheen(None).fill(fill).ink(ink).icon(ink)
    })
}

/// A 26 pt square with one icon. `label` names it and is its tooltip.
pub fn icon(icon: &'static Icon, label: impl Into<String>) -> IconButton {
    let label = label.into();
    IconButton::new(icon).variant(IconButtonVariant::GhostMuted).label(label.clone()).help(label)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Plain,
    Secondary,
    Primary,
    Quiet,
}

fn labelled(look: Look, label: String) -> Button {
    match look {
        Look::Plain => plain(label),
        Look::Secondary => secondary(label),
        Look::Primary => primary(label),
        Look::Quiet => quiet(label),
    }
}

/// `button` with `keys` in caps after its label, in the style its look takes.
fn capped(button: Button, look: Look, k: &Kit, keys: Vec<String>) -> Button {
    if keys.is_empty() {
        return button;
    }
    if look == Look::Primary {
        let font = super::keycap_font(k);
        button.trailing_with(move |ink| super::keycap_on(font, &keys, ink))
    } else {
        match super::keycap(k, &keys) {
            Some(caps) => button.trailing(caps),
            None => button,
        }
    }
}

/// A button that runs a command, before it is built.
pub struct CommandButton {
    button: Button,
    hint: Option<String>,
}

impl CommandButton {
    /// What the kit's builder takes beyond the command: a tooltip, a leading icon.
    pub fn with(mut self, f: impl FnOnce(Button) -> Button) -> Self {
        self.button = f(self.button);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let e = self.button.build(k);
        match self.hint {
            Some(keys) => e.shortcut_hint(keys),
            None => e,
        }
    }
}

/// A button that runs `command`: its press, whether it can be pressed now and the keycap after
/// its label are the command's, so a shortcut and its button never disagree.
pub fn command(look: Look, label: impl Into<String>, s: &State, k: &Kit, command: &Command) -> CommandButton {
    let keys = command.shown_caps(s);
    let hint = command.spoken().filter(|_| !keys.is_empty());
    let button = labelled(look, label.into()).disabled(command.blocked(s).is_some()).on_press(command.press());
    CommandButton { button: capped(button, look, k, keys), hint }
}

/// An icon button that runs `command`, named by it, with the command's keys in its tooltip.
pub fn icon_command(glyph: &'static Icon, s: &State, k: &Kit, command: &Command) -> El {
    let keys = command.shown_caps(s);
    let e = icon(glyph, command.name(s)).disabled(command.blocked(s).is_some()).on_press(command.press()).build(k);
    match command.spoken().filter(|_| !keys.is_empty()) {
        Some(spoken) => e.help_keys(keys).shortcut_hint(spoken),
        None => e,
    }
}

/// A dialog's main action: Return presses it from anywhere in the dialog, so it shows the key.
pub fn confirm(k: &Kit, button: Button) -> El {
    capped(button, Look::Primary, k, vec!["↵".to_owned()]).build(k).default_button()
}
