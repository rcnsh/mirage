//! View helpers every screen uses: text, marks and chips here, and the shared layouts and controls
//! in submodules.

pub mod button;
pub mod choice;
pub mod context;
pub mod engines;
pub mod group;
pub mod icons;
pub mod judge_pick;
pub mod layout;
pub mod list_detail;
pub mod model_picker;
pub mod output;
pub mod profile;
pub mod reasoning;
pub mod route_pick;
pub mod scores;
pub mod transcript;

use rune::{Color, El, TxHandler, col, el, icon, row, text};
use rune_kit::{Badge, BadgeVariant, Dialog, Keybind, Kit, Loader, Progress, SegmentedControl, TableStyle};

use crate::theme::{self, size, space};

pub use layout::{empty_state, field_row, fold, form_row, hover_row, page, quote, rail, rails, reveal, split, tools};

/// A section's name, a dialog's line of emphasis: the interface size, medium.
pub fn title(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui_medium).color(k.c.text_base)
}

pub fn label(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.small_medium).color(k.c.text_muted)
}

pub fn muted(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_muted)
}

pub fn faint(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.text_xsmall).color(k.c.text_faint)
}

/// A fact in a head line or a tools row: the interface size, faint.
pub fn fact(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_faint)
}

pub fn body(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_base).wrap()
}

pub fn mono(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.mono).color(k.c.text_base)
}

/// A column with no box, as a rail's content is. A screen laid out on rails and pages stops
/// calling these three; delete each with its last caller.
pub fn well(_: &Kit) -> El {
    col().w_full()
}

pub fn frame_row(_: &Kit) -> El {
    row().w_full()
}

pub fn panel(_: &Kit) -> El {
    col().w_full().gap(space::S)
}

pub fn rule(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_weak)
}

pub fn vrule(k: &Kit, h: f32) -> El {
    el().w(1.0).h(h).fill(k.c.border_weak)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Ok,
    Warning,
    Error,
}

impl Notice {
    fn mark(self, k: &Kit) -> (El, &'static str) {
        let (mark, tone, role) = match self {
            Notice::Ok => (&icons::CHECK, k.c.success.icon, "status"),
            Notice::Warning => (&icons::ALERT, k.c.warning.icon, "status"),
            Notice::Error => (&icons::ALERT, k.c.danger.icon, "alert"),
        };
        (icon(mark, size::ICON).color(tone).a11y_hidden(), role)
    }
}

/// One line that says how something went: a mark in the status colour, then the words. It takes
/// the place of a boxed callout everywhere.
pub fn notice(k: &Kit, level: Notice, msg: impl Into<String>) -> El {
    let (mark, role) = level.mark(k);
    let msg = msg.into();
    row()
        .w_full()
        .gap(space::S)
        .items_start()
        .role(role)
        .label(msg.clone())
        .child(mark.mt(space::HAIR))
        .child(text(msg).font(k.ty.ui).color(k.c.text_base).wrap().selectable(true).grow(1.0).shrink().w(0.0))
}

/// A notice in a few words beside the control it is about: as wide as its words, cut where there
/// is no room for them.
pub fn word(k: &Kit, level: Notice, msg: impl Into<String>) -> El {
    let (mark, role) = level.mark(k);
    let msg = msg.into();
    row().gap(space::S).items_center().shrink().min_w(0.0).role(role).label(msg.clone()).child(mark).child(text(msg).font(k.ty.ui).color(k.c.text_base).shrink().truncate())
}

pub fn error(k: &Kit, msg: &str) -> El {
    notice(k, Notice::Error, sentence(msg))
}

pub fn warning(k: &Kit, msg: &str) -> El {
    notice(k, Notice::Warning, msg)
}

pub fn ok(k: &Kit, msg: &str) -> El {
    notice(k, Notice::Ok, msg)
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

/// Messages are often built as "rename failed: …".
pub fn sentence(msg: &str) -> String {
    let mut chars = msg.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn web_tone(k: &Kit, web: &str) -> theme::Tone {
    match web {
        "tampered" => theme::tampered(k),
        "control" => theme::control(k),
        _ => theme::Tone { bg: Color::TRANSPARENT, fg: k.c.text_muted, border: k.c.border_base },
    }
}

fn chip(k: &Kit, tone: theme::Tone, s: String) -> El {
    Badge::new(s).colors(tone.bg, tone.fg, Some(tone.border)).font(theme::chip(k)).build(k)
}

/// A web's name as a chip: tampered filled, control ringed in steel.
pub fn web_chip(k: &Kit, web: &str) -> El {
    chip(k, web_tone(k, web), web.to_owned())
}

/// A web as its first letter in a 17 pt square, where a column of them has no room for the word.
pub fn web_letter(k: &Kit, web: &str) -> El {
    let tone = web_tone(k, web);
    let letter: String = web.chars().take(1).flat_map(char::to_uppercase).collect();
    row()
        .size(17.0, 17.0)
        .center()
        .radius(theme::radius::CHIP)
        .fill(tone.bg)
        .border(1.0, tone.border)
        .label(web.to_owned())
        .child(text(letter).font(rune::TextStyle { size: 11.0, line_height: 17.0, ..theme::chip(k) }).color(tone.fg).a11y_hidden())
}

/// Marks what mirage planted: a page, a search result, a line of a log.
pub fn planted_chip(k: &Kit) -> El {
    chip(k, theme::planted(k), "planted".to_owned())
}

pub fn badge(k: &Kit, s: impl Into<String>, variant: BadgeVariant) -> El {
    Badge::new(s.into()).variant(variant).font(theme::chip(k)).build(k)
}

/// A shortcut's keys, each in its own cap.
pub fn keycap(k: &Kit, keys: &[&str]) -> El {
    Keybind::new(keys).keep_case().build(k)
}

/// A 7 pt status dot.
pub fn dot(color: Color) -> El {
    el().size(7.0, 7.0).radius(3.5).fill(color)
}

/// The dot hollow: paused, waiting, nothing yet.
pub fn dot_hollow(color: Color) -> El {
    el().size(7.0, 7.0).radius(3.5).border(1.5, color)
}

/// A dot and a word, so the state reads without its colour. Every dot-and-word mark is this one.
pub fn status_mark(k: &Kit, color: Color, word: impl Into<String>) -> El {
    row().gap(6.0).items_center().child(dot(color).a11y_hidden()).child(text(word.into()).font(k.ty.text_xsmall).color(k.c.text_muted))
}

pub fn status_note(k: &Kit, color: Color, sentence: impl Into<String>) -> El {
    row().gap(space::S).items_center().grow(1.0).shrink().w(0.0).child(dot(color).a11y_hidden()).child(muted(k, sentence).wrap().grow(1.0).shrink().w(0.0))
}

pub fn running(k: &Kit) -> Color {
    k.c.text_accent
}

/// The small turning ring beside something still going.
pub fn spinner(k: &Kit) -> El {
    Loader::new().size(12.0).color(running(k)).build(k)
}

/// A thin bar. `None` sweeps: the work hasn't said how far it has got.
pub fn progress(value: Option<f32>) -> Progress {
    Progress::new(value)
}

/// A rate as a thin bar, filled to `fraction` of its width in `tone`. The number beside it says the
/// same, so a screen reader skips it.
pub fn meter(k: &Kit, fraction: Option<f64>, tone: Color, height: f32) -> El {
    let filled = fraction.unwrap_or(0.0).clamp(0.0, 1.0) as f32;
    row().h(height).radius(height / 2.0).fill(k.c.border_weak).child(el().h_full().w_frac(filled).radius(height / 2.0).fill(tone)).a11y_hidden()
}

pub fn empty(k: &Kit, s: impl Into<String>) -> El {
    faint(k, s).wrap()
}

pub fn field(k: &Kit, name: &str, control: El) -> El {
    col().w_full().gap(space::XS).child(label(k, name)).child(control)
}

pub fn spacer() -> El {
    row().grow(1.0)
}

/// Text tabs: the chosen one sits on a fill that slides to it.
pub fn tabs(labels: &[&str], selected: usize) -> SegmentedControl {
    SegmentedControl::new(labels, Some(selected))
}

/// Half the room between two columns of a table: a cell's padding on each side.
pub const CELL_PAD: f32 = 7.0;

/// A table on the content surface: 28 pt rows, a faint 12 pt head, no stripes. The kit rules off
/// every column of the head in the colour of the line under it, so the colour is cleared here and
/// [`table_frame`] draws the one line.
pub fn table_style(k: &Kit) -> TableStyle {
    TableStyle {
        row_height: k.text_size(size::ROW),
        header_height: k.text_size(size::ROW),
        cell_pad: CELL_PAD,
        font: k.ty.ui,
        mono: k.ty.mono,
        header_font: theme::head(k),
        header_text: k.c.text_faint,
        rule: Color::TRANSPARENT,
        selected: k.c.layer_02,
        stripe: Color::TRANSPARENT,
        ..TableStyle::from_kit(k)
    }
}

/// A kit table in [`table_style`], filling what holds it, with the hairline under its head. The
/// line stops with the columns' text; a row's fill runs [`CELL_PAD`] past it.
pub fn table_frame(k: &Kit, style: &TableStyle, table: El) -> El {
    let line = el().pin(Some(style.cell_pad), Some(style.header_height - 1.0), Some(style.cell_pad), None).h(1.0).fill(k.c.border_weak).a11y_hidden();
    col().w_full().grow(1.0).min_h(0.0).child(table.grow(1.0).min_h(0.0)).child(line)
}

/// Escape and its Cancel close it, so it carries no close button.
pub fn dialog(key: &str, title: impl Into<String>, width: f32) -> Dialog {
    Dialog::new(key, title).open(true).body_padded(true).close_button(false).width(width).fit()
}

/// Quiet, since it only puts the form away; stopping work is [`stop`].
pub fn cancel<M>(k: &Kit, on_press: impl rune::IntoPressHandler<M>) -> El {
    button::quiet("Cancel").on_press(on_press).build(k)
}

/// Secondary, never the danger button, which is for deleting data: what the work made so far is kept.
pub fn stop<M>(k: &Kit, label: impl Into<String>, on_press: impl rune::IntoPressHandler<M>) -> El {
    button::secondary(label).on_press(on_press).build(k)
}

/// Secondary wherever it is: a copy is often what the user came to that line for.
pub fn copy_button<M>(k: &Kit, label: impl Into<String>, on_press: impl rune::IntoPressHandler<M>) -> El {
    button::secondary(label).on_press(on_press).build(k)
}

pub fn dialog_footer(buttons: impl IntoIterator<Item = El>) -> El {
    buttons.into_iter().fold(row().gap(space::S).child(spacer()), El::child)
}

/// The kit's hover and press overlays, so every pressable answers the pointer as kit buttons do.
pub fn pressable(k: &Kit, e: El) -> El {
    k.interactive(e)
}

/// One step of the title band's trail. A link goes up to it; the last is where the screen is.
pub struct Crumb {
    pub label: String,
    pub link: Option<(String, TxHandler)>,
}

impl Crumb {
    pub fn link<M>(key: impl Into<String>, label: impl Into<String>, handler: impl rune::IntoPressHandler<M>) -> Crumb {
        Crumb { label: label.into(), link: Some((key.into(), handler.into_tx_handler())) }
    }
    pub fn here(label: impl Into<String>) -> Crumb {
        Crumb { label: label.into(), link: None }
    }
}

/// What a screen gives the title band: its trail, keyed `key`, and where the step buttons beside an
/// open item's crumb go (the item before and after it, each `None` at its end of the list).
pub struct Crumbs {
    pub key: &'static str,
    pub trail: Vec<Crumb>,
    pub step: Option<[Option<TxHandler>; 2]>,
}

impl Crumbs {
    /// A screen with nothing open: its own name.
    pub fn screen(name: &str) -> Crumbs {
        Crumbs { key: "crumbs", trail: vec![Crumb::here(name)], step: None }
    }

    pub fn open(key: &'static str, trail: Vec<Crumb>) -> Crumbs {
        Crumbs { key, trail, step: None }
    }

    pub fn step(mut self, previous: Option<TxHandler>, next: Option<TxHandler>) -> Crumbs {
        self.step = Some([previous, next]);
        self
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn clip_marks_cut_text() {
        assert_eq!(super::clip("abcdef", 3), "abc…");
        assert_eq!(super::clip("abc", 3), "abc");
    }
}
