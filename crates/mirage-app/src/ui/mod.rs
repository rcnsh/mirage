//! View helpers every screen uses: small ones here, and the shared layouts in submodules.

pub mod choice;
pub mod context;
pub mod engines;
pub mod group;
pub mod judge_pick;
pub mod list_detail;
pub mod model_picker;
pub mod output;
pub mod profile;
pub mod reasoning;
pub mod route_pick;
pub mod scores;
pub mod transcript;

use rune::{El, TxHandler, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Callout, Dialog, Kit, Progress};

use crate::theme::space;

pub fn title(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(crate::theme::title_style(k)).color(k.c.text_base)
}

pub fn label(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.small_medium).color(k.c.text_muted)
}

pub fn muted(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_muted)
}

pub fn faint(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.text_small).color(k.c.text_faint)
}

pub fn body(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_base).wrap()
}

pub fn mono(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.mono).color(k.c.text_base)
}

pub fn frame(k: &Kit) -> El {
    framed(k, col())
}

pub fn frame_row(k: &Kit) -> El {
    framed(k, row())
}

fn framed(k: &Kit, base: El) -> El {
    base.w_full().radius(k.radius.md).border(1.0, k.c.border_weak)
}

pub fn well(k: &Kit) -> El {
    frame(k).clip_rounded(k.radius.md)
}

pub fn panel(k: &Kit) -> El {
    frame(k).padding(12.0).gap(8.0).fill(k.c.bg_base)
}

pub fn rule(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_weak)
}

pub fn vrule(k: &Kit, h: f32) -> El {
    el().w(1.0).h(h).fill(k.c.border_weak)
}

pub fn error(k: &Kit, msg: &str) -> El {
    Callout::danger().description(sentence(msg)).build(k)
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

/// A dot and a word, so the state reads without its colour. Every dot-and-word mark is this one.
pub fn status_mark(k: &Kit, color: rune::Color, word: impl Into<String>) -> El {
    row().gap(4.0).items_center().child(dot(color).a11y_hidden()).child(text(word.into()).font(k.ty.text_small).color(k.c.text_muted))
}

pub fn status_note(k: &Kit, color: rune::Color, sentence: impl Into<String>) -> El {
    row().gap(8.0).items_center().grow(1.0).shrink().w(0.0).child(dot(color).a11y_hidden()).child(muted(k, sentence).wrap().grow(1.0).shrink().w(0.0))
}

pub fn running(k: &Kit) -> rune::Color {
    k.c.text_accent
}

const PROGRESS_H: f32 = 6.0;

/// `None` sweeps: the work hasn't said how far it has got.
pub fn progress(value: Option<f32>) -> Progress {
    Progress::new(value).height(PROGRESS_H)
}

pub fn empty(k: &Kit, s: impl Into<String>) -> El {
    faint(k, s).wrap()
}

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

pub fn field(k: &Kit, name: &str, control: El) -> El {
    col().w_full().gap(4.0).child(label(k, name)).child(control)
}

pub fn spacer() -> El {
    row().grow(1.0)
}

pub fn dialog(key: &str, title: impl Into<String>, width: f32) -> Dialog {
    Dialog::new(key, title).open(true).body_padded(true).width(width).fit()
}

/// Ghost, since it only puts the form away; stopping work is [`stop`].
pub fn cancel<M>(k: &Kit, on_press: impl rune::IntoPressHandler<M>) -> El {
    Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(on_press).build(k)
}

/// Neutral, never Danger, which is for deleting data: what the work made so far is kept.
pub fn stop<M>(k: &Kit, label: impl Into<String>, on_press: impl rune::IntoPressHandler<M>) -> El {
    Button::new(label.into()).variant(ButtonVariant::Neutral).on_press(on_press).build(k)
}

/// Neutral wherever it is: a copy is often what the user came to that line for.
pub fn copy_button<M>(k: &Kit, label: impl Into<String>, on_press: impl rune::IntoPressHandler<M>) -> El {
    Button::new(label.into()).variant(ButtonVariant::Neutral).on_press(on_press).build(k)
}

pub fn dialog_footer(buttons: impl IntoIterator<Item = El>) -> El {
    buttons.into_iter().fold(row().gap(8.0).child(spacer()), El::child)
}

/// The kit's hover and press overlays, so every pressable answers the pointer as kit buttons do.
pub fn pressable(k: &Kit, e: El) -> El {
    k.interactive(e)
}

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

/// Link `i` is keyed `{key}-{i}`.
pub fn breadcrumb(k: &Kit, key: &str, crumbs: Vec<Crumb>) -> El {
    let mut r = row().key(key.to_owned()).w_full().gap(8.0).items_center();
    let n = crumbs.len();
    for (i, c) in crumbs.into_iter().enumerate() {
        r = match c {
            // The link is a pointer-only hover group whose text takes `text_base` while lit, so Rune draws
            // the hover with no state of the app's.
            Crumb::Link(label, h) => {
                let link = format!("{key}-{i}");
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
