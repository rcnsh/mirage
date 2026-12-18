//! The grouped list, as System Settings draws one: a card of rows split by rules, optionally under
//! a title. Settings' sections and About's facts are both one.

use crate::theme::space;
use rune::{El, col, row};
use rune_kit::Kit;

/// A titled group: the title (and a faint note under it) above a [`card`] of `rows`.
pub fn section(k: &Kit, title: &str, note: Option<&str>, rows: Vec<El>) -> El {
    let mut head = col().w_full().gap(space::HAIR).child(super::title(k, title));
    if let Some(n) = note {
        head = head.child(super::faint(k, n.to_owned()).wrap());
    }
    col().w_full().gap(space::S).child(head).child(card(k, rows))
}

/// A card of `rows` (each an [`item`]) split by rules.
pub fn card(k: &Kit, rows: Vec<El>) -> El {
    let mut card = super::frame(k).px(space::M).py(space::HAIR).fill(k.c.bg_base);
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(super::rule(k));
        }
        card = card.child(r);
    }
    card
}

/// One row of a [`card`]: `words` at the left taking the room, `control` (a value, a switch, a
/// link) at the right.
pub fn item(words: El, control: El) -> El {
    row().w_full().gap(space::L).items_center().py(space::M).child(words.grow(1.0).shrink().min_w(0.0)).child(control)
}
