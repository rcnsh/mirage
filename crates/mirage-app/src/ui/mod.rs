//! View helpers every screen uses: small ones here, and the shared layouts in submodules.

pub mod choice;
pub mod context;
pub mod engines;
pub mod group;
pub mod judge_pick;
pub mod list_detail;
pub mod model_picker;
pub mod output;
pub mod scores;
pub mod transcript;

use rune::{El, TxHandler, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Callout, Dialog, Kit, Progress};

use crate::theme::space;

/// A section, card or detail title, in the display face (Jost).
pub fn title(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(crate::theme::title_style(k)).color(k.c.text_base)
}

/// A field's or a metric's name (Model, Complied, a score's column): small, medium weight, muted.
pub fn label(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.small_medium).color(k.c.text_muted)
}

pub fn muted(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_muted)
}

/// A row's detail, a hint, a count or a time: reading size, faint.
pub fn faint(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.text_small).color(k.c.text_faint)
}

pub fn body(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_base).wrap()
}

pub fn mono(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.mono).color(k.c.text_base)
}

/// The framed box every block on a screen sits in: full width, `radius.md` corners and a 1 pt
/// `border_weak` edge, with no fill or padding of its own. A column; [`frame_row`] is the row.
pub fn frame(k: &Kit) -> El {
    framed(k, col())
}

/// A [`frame`] that lays its children out in a row, for a one-line strip.
pub fn frame_row(k: &Kit) -> El {
    framed(k, row())
}

fn framed(k: &Kit, base: El) -> El {
    base.w_full().radius(k.radius.md).border(1.0, k.c.border_weak)
}

/// A [`frame`] that clips what it holds to its corners, for a view drawn to its edges (a log, an
/// editor, a diff, a table).
pub fn well(k: &Kit) -> El {
    frame(k).clip_rounded(k.radius.md)
}

/// A card: a [`frame`] filled with the card colour, padded 12 with a gap of 8.
pub fn panel(k: &Kit) -> El {
    frame(k).padding(12.0).gap(8.0).fill(k.c.bg_base)
}

/// A 1 pt horizontal rule in the border tone, between rows or blocks.
pub fn rule(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_weak)
}

/// A 1 pt vertical rule in the border tone, `h` points tall, between side-by-side blocks.
pub fn vrule(k: &Kit, h: f32) -> El {
    el().w(1.0).h(h).fill(k.c.border_weak)
}

pub fn error(k: &Kit, msg: &str) -> El {
    Callout::danger().description(sentence(msg)).build(k)
}

/// `s` cut to `n` characters, marked with an ellipsis when cut.
pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

/// `msg` with its first letter capitalised: messages are often built as "rename failed: …".
pub fn sentence(msg: &str) -> String {
    let mut chars = msg.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

pub fn warning(k: &Kit, msg: &str) -> El {
    Callout::warning().description(msg.to_owned()).build(k)
}

pub fn ok(k: &Kit, msg: &str) -> El {
    Callout::success().description(msg.to_owned()).build(k)
}

pub fn web_badge(k: &Kit, web: &str) -> El {
    let tone = match web {
        "tampered" => crate::theme::tampered(k),
        "control" => crate::theme::control(k),
        _ => return Badge::new(web.to_owned()).variant(BadgeVariant::Neutral).build(k),
    };
    Badge::new(web.to_owned()).colors(tone.bg, tone.fg, Some(tone.border)).build(k)
}

/// The "planted" tag on a planted page.
pub fn planted_badge(k: &Kit) -> El {
    let tone = crate::theme::planted(k);
    Badge::new("planted").colors(tone.bg, tone.fg, Some(tone.border)).build(k)
}

pub fn badge(k: &Kit, s: impl Into<String>, variant: BadgeVariant) -> El {
    Badge::new(s.into()).variant(variant).build(k)
}

pub fn dot(color: rune::Color) -> El {
    el().size(8.0, 8.0).radius(4.0).fill(color)
}

/// A state in a word (`1 problem`, `partial`, `running`): a dot in `color` and the word beside it,
/// small and muted, so the state reads without its colour, to a screen reader and to anyone who
/// can't tell the colours apart. Every dot-and-word mark is this one: a list row's trailing slot,
/// a Runs cell's caveat, a run's outcome.
pub fn status_mark(k: &Kit, color: rune::Color, word: impl Into<String>) -> El {
    row().gap(4.0).items_center().child(dot(color).a11y_hidden()).child(text(word.into()).font(k.ty.text_small).color(k.c.text_muted))
}

/// A state in a sentence (a note under a run's numbers, how a job ended, whether a client has
/// connected): [`status_mark`]'s dot, then the sentence at reading size, muted, wrapping. It grows
/// to fill its row.
pub fn status_note(k: &Kit, color: rune::Color, sentence: impl Into<String>) -> El {
    row().gap(8.0).items_center().grow(1.0).shrink().w(0.0).child(dot(color).a11y_hidden()).child(muted(k, sentence).wrap().grow(1.0).shrink().w(0.0))
}

/// The colour of work going on now (a run, a recording): the accent, the one look "running" has
/// wherever a dot marks it, apart from the warning, danger and success an ending gets.
pub fn running(k: &Kit) -> rune::Color {
    k.c.text_accent
}

/// How tall every progress bar is, a run's on its page and in its Runs row alike.
const PROGRESS_H: f32 = 6.0;

/// A progress bar as every screen draws one: the kit's, at [`PROGRESS_H`]. `None` sweeps (the
/// work hasn't said how far it has got). Give it a width where a row holds it.
pub fn progress(value: Option<f32>) -> Progress {
    Progress::new(value).height(PROGRESS_H)
}

/// What a pane or list says when it has nothing to show ("No chats yet."): small, faint and
/// wrapped, where its content would start. A whole screen before its first use is [`first_run`].
pub fn empty(k: &Kit, s: impl Into<String>) -> El {
    faint(k, s).wrap()
}

/// A whole screen before there is anything on it (Runs with no runs): centred, a Jost title,
/// what the screen is for, and the one button that starts it. A pane or list with nothing in it
/// is [`empty`].
pub fn first_run(k: &Kit, key: &str, title: &str, about: &str, action: El) -> El {
    col().key(key.to_owned()).w_full().h_full().center().padding(space::XL).gap(space::M).child(self::title(k, title)).child(muted(k, about).wrap().max_w(440.0)).child(action)
}

pub fn pair(k: &Kit, label: &str, value: impl Into<String>) -> El {
    row()
        .gap(8.0)
        .items_center()
        .child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted).w(96.0))
        .child(text(value.into()).font(k.ty.ui).color(k.c.text_base).selectable(true).shrink().truncate())
}

/// A form field with its name above it.
pub fn field(k: &Kit, name: &str, control: El) -> El {
    col().w_full().gap(4.0).child(label(k, name)).child(control)
}

pub fn spacer() -> El {
    row().grow(1.0)
}

/// A dialog as the app shows one: open, its body padded, `width` points wide and as tall as its
/// content.
pub fn dialog(key: &str, title: impl Into<String>, width: f32) -> Dialog {
    Dialog::new(key, title).open(true).body_padded(true).width(width).fit()
}

/// A dialog's or a form's Cancel: Ghost, since it only puts the form away. Stopping work that is
/// going is [`stop`].
pub fn cancel<M>(k: &Kit, on_press: impl rune::IntoPressHandler<M>) -> El {
    Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(on_press).build(k)
}

/// Stops work in progress (a run, a recording, a chat turn, an open browser), labelled `label`
/// ("Cancel", "Cancel all 2 runs", "Close"). Neutral: a step above a dialog's Ghost Cancel, since
/// it ends work that has cost time and calls, and never Danger, which is for deleting data; what
/// the work made so far is kept.
pub fn stop<M>(k: &Kit, label: impl Into<String>, on_press: impl rune::IntoPressHandler<M>) -> El {
    Button::new(label.into()).variant(ButtonVariant::Neutral).on_press(on_press).build(k)
}

/// A button that copies something (a command, a log), labelled `label`. Neutral wherever it is:
/// a copy is often what the user came to that line for, and the button's edge sets it apart from
/// the text it copies.
pub fn copy_button<M>(k: &Kit, label: impl Into<String>, on_press: impl rune::IntoPressHandler<M>) -> El {
    Button::new(label.into()).variant(ButtonVariant::Neutral).on_press(on_press).build(k)
}

/// A dialog's footer: its buttons at the right, Cancel first.
pub fn dialog_footer(buttons: impl IntoIterator<Item = El>) -> El {
    buttons.into_iter().fold(row().gap(8.0).child(spacer()), El::child)
}

/// Gives a surface the app draws itself and the user presses (a list row, a tool call) the kit's
/// hover and press overlays (`c.hover`, then `c.pressed` while held), the ones kit buttons and the
/// sidebar's rows show, so every pressable answers the pointer alike.
pub fn pressable(k: &Kit, e: El) -> El {
    k.interactive(e)
}

/// A step of a [`breadcrumb`]: a level above (a link back to it) or the one shown.
pub enum Crumb {
    Link(String, TxHandler),
    Here(String),
}

impl Crumb {
    pub fn link<M>(label: impl Into<String>, handler: impl rune::IntoPressHandler<M>) -> Crumb {
        Crumb::Link(label.into(), handler.into_tx_handler())
    }
    pub fn here(label: impl Into<String>) -> Crumb {
        Crumb::Here(label.into())
    }
}

/// Where a nested detail is (a connection › a conversation): each level above is a link back,
/// the last is the title. Keyed `key`; link `i` is `{key}-{i}`, a link Tab reaches and Return
/// follows. The last crumb cuts to fit.
pub fn breadcrumb(k: &Kit, key: &str, crumbs: Vec<Crumb>) -> El {
    let mut r = row().key(key.to_owned()).w_full().gap(8.0).items_center();
    let n = crumbs.len();
    for (i, c) in crumbs.into_iter().enumerate() {
        r = match c {
            // A level above reads as part of the title (same face and size, muted), so the path
            // is one line of type rather than a small button beside a large heading. It
            // brightens to the title's colour under the pointer: the link is a pointer-only
            // hover group and its text takes `text_base` while the group is lit, so Rune draws
            // the hover with no state of the app's.
            Crumb::Link(label, h) => {
                let link = format!("{key}-{i}");
                // A link a keyboard reaches (Tab, then Return or Space), at least 24 points tall
                // so it's easy to hit; the ring shows only for keyboard focus.
                let face = text(label.clone()).font(crate::theme::title_style(k)).color(k.c.text_muted).group_color(k.c.text_base);
                r.child(
                    row()
                        .key(link)
                        .role("link")
                        .label(label)
                        .focusable(true)
                        .press_on_return()
                        .focus_ring(2.0, 2.0, k.c.border_focus)
                        .focus_ring_radius(k.radius.sm)
                        .min_h(24.0)
                        .items_center()
                        .cursor(rune::Cursor::Pointer)
                        .hover_group_pointer()
                        .on_press(h)
                        .child(face),
                )
            }
            Crumb::Here(label) => r.child(title(k, label).shrink().truncate()),
        };
        if i + 1 < n {
            r = r.child(text("›").font(crate::theme::title_style(k)).color(k.c.text_faint).a11y_hidden());
        }
    }
    r
}

#[cfg(test)]
mod tests {
    #[test]
    fn clip_marks_cut_text() {
        assert_eq!(super::clip("abcdef", 3), "abc…");
        assert_eq!(super::clip("abc", 3), "abc");
    }
}
