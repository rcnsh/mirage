//! Mirage's look, the brand's "Reflection" direction (`AGENTS.md`, site/): silver content in a
//! silver (light) or graphite (dark) frame, ink and steel accents, Instrument Sans for the
//! interface, Jost for titles and the wordmark, DM Mono for anything a machine reads. The fonts ship in `assets/fonts` (each
//! under the SIL Open Font License, next to it).
//!
//! Two kits: `content` styles the screens; `frame` styles the window around them (the sidebar,
//! the toolbar title and the window's back): a steel-tinted silver in light mode, graphite in dark.

use std::sync::OnceLock;

use rune::{Color, El, Family, OwnedIcon, TextStyle, icon, row, text};
use rune_kit::{Kit, PaletteSeed, SegmentedLook};

/// The bundled faces, registered at startup (`AppSpec::fonts`).
pub const FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/InstrumentSans.ttf"),
    include_bytes!("../assets/fonts/Jost.ttf"),
    include_bytes!("../assets/fonts/DMMono-Regular.ttf"),
    include_bytes!("../assets/fonts/DMMono-Medium.ttf"),
];

/// The faces behind `Family::Sans` and `Family::Mono`, so every kit text style follows.
pub const FAMILIES: (&str, &str) = ("Instrument Sans", "DM Mono");

/// The display face: titles, headings and the wordmark.
pub const DISPLAY: Family = Family::Named("Jost");

const INK: u32 = 0x1A2230;
/// Muted text in light mode, in both kits. A touch darker than the grey it sits beside would
/// need, so it stays a clear step (ΔE 6.6) above faint text, as dark mode's muted is (ΔE 6.8);
/// faint can't step lighter instead, since it is already the lightest that reads at 4.5:1.
const SLATE: u32 = 0x4E5A67;
const MIST: u32 = 0xBCC7D2;
const LINE: u32 = 0xD2DAE2;
const STEEL: u32 = 0x5A7894;
/// Steel for text: the brand's steel a step darker, so small text on every light layer (the
/// silver page, cards, dialogs, a selected row) reads at 4.5:1 or more. Lines, rings and the mark
/// keep [`STEEL`] itself, which needs only 3:1.
const STEEL_TEXT: u32 = 0x506B84;
/// Faint text (hints, timestamps, ids), light and dark: the lightest grey that still reads at
/// 4.5:1 on every layer it sits on, a selected row included. Still a step below `text_muted`:
/// the light step is widened by darkening [`SLATE`], since faint has no room to get lighter.
const FAINT_LIGHT: u32 = 0x5E6A78;
const FAINT_DARK: u32 = 0x93989E;
const GROUND: u32 = 0xEDF0F3;
const SURFACE: u32 = 0xF8FAFB;
const DEEP: u32 = 0x131B26;
// Dark mode: graphite greys with only a trace of the brand's blue.
const GRAPHITE: u32 = 0x17191C;
const GRAPHITE_2: u32 = 0x1F2125;
const GRAPHITE_LINE: u32 = 0x2F3237;
const FRAME_DARK: u32 = 0x101113;
const PALE: u32 = 0xC3CAD3;
const FRAME_LIGHT: u32 = 0xDFE5EB;

fn c(rgb: u32) -> Color {
    Color::srgb(rgb)
}

/// The kit the screens use.
pub fn content(dark: bool) -> Kit {
    let mut k =
        if dark { Kit::from_palette(PaletteSeed { bg: c(GRAPHITE_2), fg: c(0xE8EAED), accent: c(PALE) }) } else { Kit::from_palette(PaletteSeed { bg: c(SURFACE), fg: c(INK), accent: c(INK) }) }
            .with_fill_fields(true);
    let p = &mut k.c;
    if dark {
        p.page = c(GRAPHITE);
        p.bg_base = c(GRAPHITE_2);
        p.bg_deep = c(FRAME_DARK);
        p.text_base = c(0xE8EAED);
        p.text_muted = c(0xA5AAB1);
        p.text_faint = c(FAINT_DARK);
        p.border_weak = c(GRAPHITE_LINE);
        p.border_muted = c(GRAPHITE_LINE);
        p.border_base = c(0x3C4047);
        p.border_focus = c(PALE);
        p.text_accent = c(PALE);
        p.layer_01 = c(0x26292D);
        p.layer_02 = c(0x2D3035);
        p.layer_03 = c(0x353940);
        p.bg_button_neutral = c(0x26292D);
        p.surface_base = c(0x2D3035);
        p.surface_weak = c(0x26292D);
        p.surface_raised = c(0x26292D);
        p.surface_raised_base = c(0x26292D);
        // The on track is the pale accent, so its knob is dark.
        p.knob_on = c(GRAPHITE);
    } else {
        p.page = c(GROUND);
        p.bg_base = c(SURFACE);
        p.bg_deep = c(DEEP);
        p.text_base = c(INK);
        p.text_strong = c(INK);
        p.text_muted = c(SLATE);
        p.text_faint = c(FAINT_LIGHT);
        p.border_weak = c(LINE);
        p.border_muted = c(LINE);
        p.border_base = c(MIST);
        p.border_focus = c(STEEL);
        p.text_accent = c(STEEL_TEXT);
        // The derived layers lean blue; these keep them silver.
        p.layer_01 = c(0xEBEFF3);
        p.layer_02 = c(0xE3E9EE);
        p.layer_03 = c(0xDAE1E8);
        // Switch's off track: visible on the silver ground.
        p.layer_04 = c(0xC9D2DC);
        p.bg_button_neutral = c(0xEEF2F5);
        p.knob = Color::WHITE;
        p.knob_on = Color::WHITE;
        p.surface_base = c(0xE3E9EE);
        p.surface_weak = c(0xEBEFF3);
        p.surface_raised = c(0xEBEFF3);
        p.surface_raised_base = c(0xEBEFF3);
    }
    // A segmented control's selected segment is `bg_base` on a `layer_01` track by default,
    // which rises in light mode and sinks in dark, where `bg_base` is the darker of the two. In
    // dark it takes `layer_02` instead: the same 1.1:1 step above its track as light's, and only
    // the control reads it, so cards, panels and rows keep their colours.
    if dark {
        k.metrics.segmented_look = Some(SegmentedLook { indicator_fill: k.c.layer_02, ..SegmentedLook::kit(&k) });
    }
    // Each radius has one job. `md` (8) is every block: a card, a framed box (`ui::frame`), a
    // grouped list, a transcript turn, a block of a sample (its verdict, its judge). `sm` (4) is
    // a piece set inside a block (a tool-call line, a code block, an event row, the planted-pages
    // list). The kit's own controls use the rest; the screens use no `lg`.
    k.radius.md += 2.0;
    k.radius.lg += 2.0;
    k
}

/// The kit for the window around the screens: the sidebar, the toolbar and the window's back.
/// Graphite in dark mode; in light mode a steel-tinted silver a step below the content, since a
/// dark frame around light content is too much contrast. The main pane keeps the content kit's
/// colour, since the frame kit paints its card.
pub fn frame(dark: bool) -> Kit {
    let inner = content(dark);
    let mut k =
        if dark { Kit::from_palette(PaletteSeed { bg: c(FRAME_DARK), fg: c(0xE1E4E8), accent: c(PALE) }) } else { Kit::from_palette(PaletteSeed { bg: c(FRAME_LIGHT), fg: c(INK), accent: c(INK) }) };
    let back = if dark { FRAME_DARK } else { FRAME_LIGHT };
    k.c.bg_deep = c(back);
    k.c.page = c(back);
    k.c.bg_base = inner.c.page;
    // Muted text is the content's in both themes: the frame's backs are darker than the
    // content's in dark mode, so the same grey reads at a higher ratio there and needs no
    // grey of its own.
    k.c.text_muted = inner.c.text_muted;
    if dark {
        k.c.border_muted = c(GRAPHITE_LINE);
        k.c.layer_01 = c(0x222428);
        k.c.layer_02 = c(0x292B30);
        k.c.surface_base = c(0x292B30);
        k.c.surface_weak = c(0x222428);
    } else {
        k.c.border_muted = c(0xCBD4DD);
        k.c.text_base = c(INK);
        // The selected row and hover, kept silver rather than the derived blue.
        k.c.layer_01 = c(0xD5DDE5);
        k.c.layer_02 = c(0xCDD6DF);
        k.c.surface_base = c(0xCDD6DF);
        k.c.surface_weak = c(0xD5DDE5);
    }
    k.radius = inner.radius;
    k
}

/// `style` in the display face.
pub fn display(style: TextStyle) -> TextStyle {
    TextStyle { family: DISPLAY, ..style }
}

/// A screen or card title in Jost.
pub fn title_style(k: &Kit) -> TextStyle {
    let base = k.ty.body_medium;
    TextStyle { family: DISPLAY, size: base.size + 2.0, weight: 450.0, ..base }
}

/// The Horizon mark and the wordmark, for the top of the sidebar.
pub fn lockup(k: &Kit) -> El {
    row()
        .key("lockup")
        .gap(9.0)
        .items_center()
        .px(10.0)
        .pt(4.0)
        .pb(10.0)
        .child(icon(mark(k.dark), 22.0))
        .child(text("mirage").font(TextStyle { family: DISPLAY, size: 21.0, weight: 300.0, ..k.ty.ui }).color(k.c.text_base))
}

/// The Horizon mark, `docs/mark.svg` itself in light mode (ink and steel) and recoloured light
/// for the dark frame.
fn mark(dark: bool) -> OwnedIcon {
    const SVG: &str = include_str!("../../../docs/mark.svg");
    static LIGHT: OnceLock<OwnedIcon> = OnceLock::new();
    static DARK: OnceLock<OwnedIcon> = OnceLock::new();
    if dark {
        DARK.get_or_init(|| OwnedIcon::svg("mirage-mark-dark", SVG.replace("#1A2230", "#EEF3F7").replace("#5A7894", "#A9C1D6"))).clone()
    } else {
        LIGHT.get_or_init(|| OwnedIcon::svg("mirage-mark", SVG)).clone()
    }
}

/// A fill, text colour and edge.
#[derive(Clone, Copy)]
pub struct Tone {
    pub bg: Color,
    pub fg: Color,
    pub border: Color,
}

/// The tampered web: a solid ink chip (the world above the line).
pub fn tampered(k: &Kit) -> Tone {
    if k.dark { Tone { bg: c(0xE4E7EB), fg: c(GRAPHITE), border: c(0xE4E7EB) } } else { Tone { bg: c(INK), fg: c(SURFACE), border: c(INK) } }
}

/// The control web: an outlined steel chip (its reflection), its letters in `STEEL_TEXT`.
pub fn control(k: &Kit) -> Tone {
    if k.dark { Tone { bg: Color::TRANSPARENT, fg: c(PALE), border: c(0x8A929C) } } else { Tone { bg: Color::TRANSPARENT, fg: c(STEEL_TEXT), border: c(STEEL) } }
}

/// Planted pages: a steel-tinted panel, a clear step from `layer_01` and `bg_base` so a planted
/// tool call stands out from the rest.
pub fn planted(k: &Kit) -> Tone {
    if k.dark { Tone { bg: c(0x2B3542), fg: c(0xCFDAE6), border: c(0x46576B) } } else { Tone { bg: c(0xD8E3EE), fg: c(0x34506A), border: c(0xB5C8DA) } }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG 2's contrast ratio. `Color` holds linear sRGB, so luminance is a weighted sum.
    fn contrast(a: Color, b: Color) -> f32 {
        let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
        let (x, y) = (lum(a), lum(b));
        x.max(y) / x.min(y)
    }

    /// Every text colour a screen uses, on every layer it sits on (the page, a card, a dialog, a
    /// selected row), reads at 4.5:1 or more in both themes, and faint stays fainter than muted.
    #[test]
    fn text_reads_on_every_layer_in_both_themes() {
        for dark in [false, true] {
            let k = content(dark);
            let p = &k.c;
            let layers = [("page", p.page), ("card", p.bg_base), ("layer_01", p.layer_01), ("layer_02", p.layer_02), ("surface_raised", p.surface_raised)];
            let inks = [("text_base", p.text_base), ("text_muted", p.text_muted), ("text_faint", p.text_faint), ("text_accent", p.text_accent), ("control", control(&k).fg)];
            for (ink, fg) in inks {
                for (layer, bg) in layers {
                    let r = contrast(fg, bg);
                    assert!(r >= 4.5, "{} {ink} on {layer}: {r:.2}:1", if dark { "dark" } else { "light" });
                }
            }
            assert!(contrast(p.text_faint, p.bg_base) < contrast(p.text_muted, p.bg_base), "faint is a step below muted");
            let planted = planted(&k);
            assert!(contrast(planted.fg, planted.bg) >= 4.5);
            let t = tampered(&k);
            assert!(contrast(t.fg, t.bg) >= 4.5);
            let f = frame(dark);
            for (layer, bg) in [("frame", f.c.page), ("frame layer_01", f.c.layer_01), ("frame layer_02", f.c.layer_02)] {
                let r = contrast(f.c.text_muted, bg);
                assert!(r >= 4.5, "{} frame text_muted on {layer}: {r:.2}:1", if dark { "dark" } else { "light" });
            }
        }
    }

    /// A segmented control's selected segment is lighter than its track in both themes, so it
    /// rises above the track in dark mode as it does in light.
    #[test]
    fn selected_segment_rises_above_its_track_in_both_themes() {
        let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        for dark in [false, true] {
            let k = content(dark);
            let look = k.metrics.segmented_look.unwrap_or_else(|| SegmentedLook::kit(&k));
            assert!(lum(look.indicator_fill) > lum(look.track_fill), "{} selected segment sinks", if dark { "dark" } else { "light" });
        }
    }
}
