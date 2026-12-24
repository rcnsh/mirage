//! A titled group of rows, for Settings' sections and About's facts: a rail section whose content is
//! the rows, one under another.

use crate::theme::space;
use rune::{El, col, row};
use rune_kit::Kit;

pub fn section(k: &Kit, title: &str, note: Option<&str>, rows: Vec<El>) -> El {
    super::rail(k, title, note, card(k, rows))
}

pub fn card(_: &Kit, rows: Vec<El>) -> El {
    col().w_full().children(rows)
}

pub fn item(words: El, control: El) -> El {
    row().w_full().gap(space::L).items_center().min_h(crate::theme::size::CONTROL).py(6.0).child(words.grow(1.0).shrink().min_w(0.0)).child(control)
}
