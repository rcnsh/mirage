//! View helpers every screen uses: text, marks and chips here, and the shared layouts and controls
//! in submodules.

pub mod button;
pub mod choice;
pub mod context;
pub mod engines;
pub mod icons;
pub mod judge_pick;
pub mod layout;
pub mod list_detail;
pub mod model_picker;
pub mod output;
pub mod palette;
pub mod profile;
pub mod reasoning;
pub mod route_pick;
pub mod scores;
pub mod transcript;

use rune::{Color, El, TextStyle, TxHandler, col, el, icon, row, text};
use rune_kit::{Badge, BadgeVariant, Dialog, Kit, Loader, Progress, SegmentedControl, TableStyle};

use crate::state::State;
use crate::theme::{self, size, space};

pub use layout::{EDGE, NAME_PAD, empty_state, field_row, fold, form, form_line, form_row, form_words, head_line, hover_row, line, quote, rail, rails, reveal, split, tools};

/// A section's name, a dialog's line of emphasis: the interface size, medium.
pub fn title(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui_medium).color(k.c.text_base)
}

pub fn muted(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_muted)
}

pub fn faint(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.text_xsmall).color(k.c.text_faint)
}

/// A fact in a head line or a tools row, what a form row says under a name: the interface size, faint.
pub fn fact(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_faint)
}

pub fn body(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_base).wrap()
}

pub fn mono(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.mono).color(k.c.text_base)
}

pub fn rule(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_weak)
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

/// One line that says how something went: a mark in the status colour, then the words.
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

pub fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A path under the home folder as `~/…`.
pub fn home_relative(path: &std::path::Path) -> String {
    match std::env::home_dir().as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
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

/// A shortcut's keys, each in its own ringed cap; nothing for no keys. Drawn for the eye alone:
/// what it sits in says its keys to assistive technology.
pub fn keycap(k: &Kit, keys: &[String]) -> Option<El> {
    (!keys.is_empty()).then(|| caps(keycap_font(k), keys, k.c.border_base, Color::TRANSPARENT, k.c.text_muted))
}

/// The caps on a filled button: no ring, a wash of the button's own ink.
pub fn keycap_on(font: TextStyle, keys: &[String], ink: Color) -> El {
    caps(font, keys, Color::TRANSPARENT, ink.alpha(0.2), ink)
}

pub fn keycap_font(k: &Kit) -> TextStyle {
    TextStyle { size: 11.0, line_height: 17.0, ..theme::chip(k) }
}

fn caps(font: TextStyle, keys: &[String], ring: Color, fill: Color, ink: Color) -> El {
    // The modifiers and arrows are drawn, so a cap never depends on the font holding the glyph.
    let drawn = |key: &str| {
        rune::HelpKey::modifier_icon(key).or(match key {
            "↵" => Some(&icons::RETURN),
            "↑" => Some(&icons::ARROW_UP),
            "↓" => Some(&icons::ARROW_DOWN),
            _ => None,
        })
    };
    let cap = |key: &String| {
        let face = match drawn(key) {
            Some(glyph) => icon(glyph, 11.0).color(ink),
            None => text(key.clone()).font(font).color(ink),
        };
        row().h(17.0).min_w(17.0).px(4.0).center().radius(theme::radius::CHIP).fill(fill).border(1.0, ring).child(face)
    };
    row().gap(3.0).items_center().children(keys.iter().map(cap)).a11y_hidden()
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
    marked(k, dot(color), word.into())
}

/// The mark with its dot hollow: waiting, nothing yet.
pub fn status_waiting(k: &Kit, word: impl Into<String>) -> El {
    marked(k, dot_hollow(k.c.icon_faint), word.into())
}

fn marked(k: &Kit, dot: El, word: String) -> El {
    row().gap(6.0).items_center().shrink().min_w(0.0).child(dot.a11y_hidden()).child(text(word).font(k.ty.text_xsmall).color(k.c.text_muted).shrink().truncate())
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
    button::secondary(label).leading_with(|ink| icon(&icons::COPY, size::ICON).color(ink)).on_press(on_press).build(k)
}

/// A dialog that asks one name: the field, and under it why the name didn't do.
pub fn name_field(k: &Kit, input: El, error: Option<&str>) -> El {
    field_row(k, "Name", col().w_full().gap(space::S).child(input).children(error.map(|e| self::error(k, e))))
}

/// Why a dialog was refused, over its buttons: outside the form, which scrolls where the window is short, so
/// the refusal always shows.
pub fn footer_with_refusal(k: &Kit, refusal: Option<&str>, key: impl Into<String>, buttons: El) -> El {
    match refusal {
        Some(why) => col().w_full().gap(space::S).child(error(k, why).key(key.into())).child(buttons),
        None => buttons,
    }
}

pub fn dialog_footer(buttons: impl IntoIterator<Item = El>) -> El {
    buttons.into_iter().fold(row().gap(space::S).child(spacer()), El::child)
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

/// The list an open item is stepped through: its ids in the order shown, the one open, and what
/// opens another.
pub struct Step {
    pub ids: Vec<String>,
    pub current: String,
    pub open: fn(&mut State, &str),
}

impl Step {
    /// The id `by` places from the open one, `None` past either end of the list.
    pub fn to(&self, by: isize) -> Option<&str> {
        let at = self.ids.iter().position(|id| *id == self.current)?;
        self.ids.get(at.checked_add_signed(by)?).map(String::as_str)
    }
}

/// What a screen gives the title band: its trail, keyed `key`, and the list the step buttons
/// beside an open item's crumb move through.
pub struct Crumbs {
    pub key: &'static str,
    pub trail: Vec<Crumb>,
    pub step: Option<Step>,
}

impl Crumbs {
    /// A screen with nothing open: its own name.
    pub fn screen(name: &str) -> Crumbs {
        Crumbs { key: "crumbs", trail: vec![Crumb::here(name)], step: None }
    }

    pub fn open(key: &'static str, trail: Vec<Crumb>) -> Crumbs {
        Crumbs { key, trail, step: None }
    }

    pub fn step(mut self, ids: Vec<String>, current: &str, open: fn(&mut State, &str)) -> Crumbs {
        self.step = Some(Step { ids, current: current.to_owned(), open });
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
