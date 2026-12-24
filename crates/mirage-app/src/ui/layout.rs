//! The layouts a screen is built from. Nothing here draws a box: structure is a label column, a
//! hairline, a row that answers the pointer.

use rune::{El, ScrollSpec, TextStyle, col, icon, row, text};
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

/// The line under the title band: what the open item is from its start, what can be done with it
/// at its end, and a hairline under it.
pub fn head_line(k: &Kit) -> El {
    row().w_full().h(40.0).px(size::INSET).pb(space::S).gap(space::S).items_center().border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
}

/// One line of a rail section: as tall as a control, so words and a button on it sit level.
pub fn line() -> El {
    row().w_full().min_h(size::CONTROL).gap(space::S).items_center()
}

/// A tab's label and a quiet button's sit this far inside their fills, so one at a line's end steps
/// out by it to put its words on the line.
pub const EDGE: f32 = 9.0;

/// A name's 20 pt line sits this far under the top of a 26 pt control line, so a section's first
/// name is level with the section's own.
pub const NAME_PAD: f32 = (size::CONTROL - 20.0) / 2.0;

/// A rail section's form rows, one under another. With the padding a name carries, the 6 pt between
/// them is the 12 the design keeps between rows.
pub fn form(rows: Vec<El>) -> El {
    col().w_full().gap(6.0).children(rows)
}

/// A form row: what a setting is called (and an optional note) with its control at the end.
pub fn form_row(k: &Kit, label: &str, note: Option<&str>, control: El) -> El {
    form_line(form_words(k, label, note.map(|n| super::fact(k, n.to_owned()).wrap())), control)
}

/// A setting's name with what says more about it under it, no wider than a line reads well.
pub fn form_words(k: &Kit, label: &str, note: Option<El>) -> El {
    let words = col().py(NAME_PAD).child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_base).wrap());
    match note {
        Some(n) => words.child(row().w_full().max_w(size::NOTE).child(n.grow(1.0).shrink().w(0.0))),
        None => words,
    }
}

/// A form row of anything: words from its start, their control at its end.
pub fn form_line(words: El, control: El) -> El {
    row().w_full().gap(space::L).items_center().min_h(size::CONTROL).child(words.grow(1.0).shrink().min_w(0.0)).child(control)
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

/// A disclosure's head: a 36 pt line whose chevron turns as what is under it folds open. `head`
/// is the line after the chevron, and names it unless the caller labels it. It takes the room its
/// row leaves, so an action beside it stays out of the press.
pub fn fold<M>(k: &Kit, key: impl Into<String>, open: bool, head: El, toggle: impl rune::IntoPressHandler<M>) -> El {
    let turned = if open { std::f32::consts::FRAC_PI_2 } else { 0.0 };
    row()
        .key(key.into())
        .h(size::FOLD)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(space::S)
        .items_center()
        .radius(k.radius.md)
        .role("button")
        .expanded(open)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, k.c.border_focus)
        .focus_ring_radius(k.radius.md)
        .on_press(toggle)
        .child(icon(&super::icons::RIGHT, 12.0).color(k.c.text_faint).icon_rotation(turned).a11y_hidden())
        .child(head)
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

/// Two columns of equal width with a hairline between them, as tall as the taller.
pub fn split(k: &Kit, left: El, right: El) -> El {
    let side = |e: El| col().grow(1.0).shrink().w(0.0).child(e);
    row().w_full().items_stretch().child(side(left).pr(space::XL)).child(side(right).pl(space::XL).border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak))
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
