//! The buttons. Each is a kit `Button` ready for its key, handler and, later, a keycap in
//! `trailing`, so a screen never picks a variant or a skin itself.

use rune::Icon;
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit};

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
    Button::new(label).variant(ButtonVariant::Contrast).skin_with(move |skin| skin.sheen(None).fill(fill).ink(ink).icon(ink))
}

/// A 26 pt square with one icon. `label` names it and is its tooltip.
pub fn icon(icon: &'static Icon, label: impl Into<String>) -> IconButton {
    let label = label.into();
    IconButton::new(icon).variant(IconButtonVariant::GhostMuted).label(label.clone()).help(label)
}
