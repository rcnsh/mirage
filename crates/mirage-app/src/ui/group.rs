//! The grouped list, as System Settings draws one: a card of rows split by rules, optionally under
//! a title. Settings' sections and About's facts are both one.

use rune::{El, col, row, text};
use rune_kit::Kit;

/// A titled group: the title (and a faint note under it) above a [`card`] of `rows`.
pub fn section(k: &Kit, title: &str, note: Option<&str>, rows: Vec<El>) -> El {
    let mut head = col().w_full().gap(2.0).child(super::title(k, title));
    if let Some(n) = note {
        head = head.child(text(n.to_owned()).font(k.ty.text_small).color(k.c.text_faint).wrap());
    }
    col().w_full().gap(8.0).child(head).child(card(k, rows))
}

/// A card of `rows` (each an [`item`]) split by rules.
pub fn card(k: &Kit, rows: Vec<El>) -> El {
    let mut card = super::frame(k).px(12.0).py(2.0).fill(k.c.bg_base);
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
    row().w_full().gap(16.0).items_center().py(10.0).child(words.grow(1.0).shrink().min_w(0.0)).child(control)
}
