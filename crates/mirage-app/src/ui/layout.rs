//! The layouts a screen is built from. Nothing here draws a box: structure is a label column, a
//! hairline, a row that answers the pointer.

use rune::{El, ScrollSpec, TextStyle, col, row, text};
use rune_kit::Kit;

use crate::theme::{size, space};

/// A rail section: its name, and an optional note under it, in a 136 pt column with its content
/// beside it. A page stacks them with [`rails`].
pub fn rail(k: &Kit, title: &str, note: Option<&str>, content: El) -> El {
    let mut name = col().w(size::RAIL).gap(space::HAIR).child(text(title.to_owned()).font(TextStyle { line_height: size::CONTROL, ..k.ty.ui_medium }).color(k.c.text_base).wrap());
    if let Some(n) = note {
        name = name.child(super::faint(k, n.to_owned()).wrap());
    }
    row().w_full().gap(size::RAIL_GAP).items_start().py(size::RAIL_PAD).child(name).child(col().grow(1.0).shrink().w(0.0).child(content))
}

/// Sections stacked, a hairline under each but the last.
pub fn rails(k: &Kit, sections: Vec<El>) -> El {
    let last = sections.len().saturating_sub(1);
    sections.into_iter().enumerate().fold(col().w_full(), |page, (i, s)| page.child(if i < last { s.border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak) } else { s }))
}

/// A form row: what a setting is called (and an optional note) with its control at the end.
pub fn form_row(k: &Kit, label: &str, note: Option<&str>, control: El) -> El {
    let mut words = col().grow(1.0).shrink().min_w(0.0).child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_base).wrap());
    if let Some(n) = note {
        words = words.child(super::faint(k, n.to_owned()).wrap());
    }
    row().w_full().gap(space::L).items_center().min_h(size::CONTROL).py(6.0).child(words).child(control)
}

/// A dialog's field: its name in the label column, level with the control's first line, and the
/// control with whatever it says under it.
pub fn field_row(k: &Kit, name: &str, control: El) -> El {
    let label = text(name.to_owned()).font(TextStyle { line_height: size::ROW, ..k.ty.ui }).color(k.c.text_muted).wrap();
    row().w_full().gap(size::LABEL_GAP).items_start().child(col().w(size::LABEL).child(label)).child(col().grow(1.0).shrink().w(0.0).min_h(size::ROW).justify_center().child(control))
}

/// A 28 pt row that takes the hover fill under the pointer. Give it `on_press` to make it open
/// something; [`reveal`] holds the actions it shows only then.
pub fn hover_row(k: &Kit, key: impl Into<String>) -> El {
    row().key(key.into()).w_full().min_h(size::ROW).px(space::S).gap(10.0).items_center().radius(k.radius.md).hover_group().hover(k.c.layer_01).press(k.c.layer_02)
}

/// A row's actions, shown while the pointer is on the row keyed `row` or the keyboard is inside it.
pub fn reveal(row: &str, actions: El) -> El {
    actions.group_opacity(0.0, 1.0).group_focus_within(row.to_owned())
}

/// The row under the title band: a count or what the screen shows at the start, filters and
/// actions after it, the primary action last.
pub fn tools(_: &Kit) -> El {
    row().w_full().h(size::TOOLS).px(size::INSET).gap(space::S).items_center()
}

/// A screen's body: scrolls as a whole, inset from the main column's sides.
pub fn page(key: impl Into<String>, body: El) -> El {
    col().key(key.into()).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(col().w_full().px(size::INSET).pb(space::XXL).child(body))
}

/// Two columns of equal width with a hairline between them.
pub fn split(k: &Kit, left: El, right: El) -> El {
    let side = |e: El| col().grow(1.0).shrink().w(0.0).child(e);
    row().w_full().items_start().child(side(left).pr(space::XL)).child(side(right).pl(space::XL).border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak))
}

/// Quoted text or code, behind a guide line down its left.
pub fn quote(k: &Kit, content: El) -> El {
    col().w_full().pl(space::M).border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_base).child(content)
}

/// What a screen with nothing to show says: a short heading, a sentence, and the action that
/// makes the first thing.
pub fn empty_state(k: &Kit, key: &str, title: &str, about: &str, action: Option<El>) -> El {
    let mut e = col()
        .key(key.to_owned())
        .w_full()
        .max_w(440.0)
        .py(space::XXL + space::XL)
        .gap(space::XS)
        .child(text(title.to_owned()).font(k.ty.body_medium).color(k.c.text_base))
        .child(super::muted(k, about.to_owned()).wrap());
    if let Some(a) = action {
        e = e.child(row().pt(space::M).child(a));
    }
    e
}
