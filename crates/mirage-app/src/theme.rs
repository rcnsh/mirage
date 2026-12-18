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
/// The brand's steel: lines, focus rings, the control chip's edge, the mark, and the tray icon
/// where no OS tints it (`tray.rs`).
pub(crate) const STEEL: u32 = 0x5A7894;
/// Steel for text: the brand's steel a step darker, so small text on every light layer (the
/// silver page, cards, dialogs, a selected row) reads at 4.5:1 or more. Lines, rings and the mark
/// keep [`STEEL`] itself, which needs only 3:1.
const STEEL_TEXT: u32 = 0x506B84;
/// Faint text (hints, timestamps, ids), light and dark: the lightest grey that still reads at
/// 4.5:1 on every layer it sits on, a selected row included. Still a step below `text_muted`:
/// the light step is widened by darkening [`SLATE`], since faint has no room to get lighter.
const FAINT_LIGHT: u32 = 0x5E6A78;
const FAINT_DARK: u32 = 0x93989E;
/// The light page, and `layer_01` (the first step below a card: a segmented control's track,
/// raised and weak surfaces). The two were 0.7 ΔE apart, which no eye tells apart, so they are
/// one colour.
const GROUND: u32 = 0xEDF0F3;
/// A card, a dialog, an input: the lightest light layer.
const SURFACE: u32 = 0xF8FAFB;
// The light layers below `GROUND`, kept silver where the kit's derived ones lean blue.
/// `layer_02` and `surface_base`: a selected row, a sunk panel.
const SILVER_2: u32 = 0xE3E9EE;
/// `layer_03`: the deepest fill a screen sits text on.
const SILVER_3: u32 = 0xDAE1E8;
/// `layer_04`: a switch's off track, visible on the silver ground.
const SILVER_4: u32 = 0xC9D2DC;
const DEEP: u32 = 0x131B26;
// Dark mode: graphite greys with only a trace of the brand's blue, from the page up.
const GRAPHITE: u32 = 0x17191C;
/// A card, a dialog, an input in dark mode.
const GRAPHITE_2: u32 = 0x1F2125;
/// `layer_01` in dark mode, a step above a card: a neutral button, raised and weak surfaces.
const GRAPHITE_3: u32 = 0x26292D;
/// `layer_02` and `surface_base` in dark mode: a selected row, a selected segment.
const GRAPHITE_4: u32 = 0x2D3035;
/// `layer_03` in dark mode.
const GRAPHITE_5: u32 = 0x353940;
const GRAPHITE_LINE: u32 = 0x2F3237;
/// `border_base` in dark mode: a field's or control's edge, a step above [`GRAPHITE_LINE`].
const GRAPHITE_EDGE: u32 = 0x3C4047;
/// Text in dark mode, and the tampered chip's fill (light mode's is its text colour too, ink).
const SNOW: u32 = 0xE8EAED;
/// Muted text in dark mode, in both kits.
const MUTED_DARK: u32 = 0xA5AAB1;
const PALE: u32 = 0xC3CAD3;
// The window's frame (`frame`): its back, then its selected row and hover, light and dark.
const FRAME_LIGHT: u32 = 0xDFE5EB;
/// The frame's selected row in light mode (`layer_01`, `surface_weak`).
const FRAME_LIGHT_1: u32 = 0xD5DDE5;
/// The frame's hover in light mode (`layer_02`, `surface_base`).
const FRAME_LIGHT_2: u32 = 0xCDD6DF;
/// The frame's lines in light mode, a touch darker than its hover.
const FRAME_LINE_LIGHT: u32 = 0xCBD4DD;
const FRAME_DARK: u32 = 0x101113;
/// The frame's selected row in dark mode (`layer_01`, `surface_weak`).
const FRAME_DARK_1: u32 = 0x222428;
/// The frame's hover in dark mode (`layer_02`, `surface_base`).
const FRAME_DARK_2: u32 = 0x292B30;

fn c(rgb: u32) -> Color {
    Color::srgb(rgb)
}

/// The kit the screens use.
pub fn content(dark: bool) -> Kit {
    let mut k = if dark { Kit::from_palette(PaletteSeed { bg: c(GRAPHITE_2), fg: c(SNOW), accent: c(PALE) }) } else { Kit::from_palette(PaletteSeed { bg: c(SURFACE), fg: c(INK), accent: c(INK) }) }
        .with_fill_fields(true);
    let p = &mut k.c;
    if dark {
        p.page = c(GRAPHITE);
        p.bg_base = c(GRAPHITE_2);
        p.bg_deep = c(FRAME_DARK);
        p.text_base = c(SNOW);
        p.text_muted = c(MUTED_DARK);
        p.text_faint = c(FAINT_DARK);
        p.border_weak = c(GRAPHITE_LINE);
        p.border_muted = c(GRAPHITE_LINE);
        p.border_base = c(GRAPHITE_EDGE);
        p.border_focus = c(PALE);
        p.text_accent = c(PALE);
        p.layer_01 = c(GRAPHITE_3);
        p.layer_02 = c(GRAPHITE_4);
        p.layer_03 = c(GRAPHITE_5);
        p.bg_button_neutral = c(GRAPHITE_3);
        p.surface_base = c(GRAPHITE_4);
        p.surface_weak = c(GRAPHITE_3);
        p.surface_raised = c(GRAPHITE_3);
        p.surface_raised_base = c(GRAPHITE_3);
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
        p.layer_01 = c(GROUND);
        p.layer_02 = c(SILVER_2);
        p.layer_03 = c(SILVER_3);
        p.layer_04 = c(SILVER_4);
        // A neutral button is white, lighter than both the page and a card, as dark mode's
        // (`GRAPHITE_3`) is lighter than both of its. Its old #EEF2F5 was the page's colour to the
        // eye (0.7 ΔE), so on the page a button read by its edge alone.
        p.bg_button_neutral = Color::WHITE;
        p.knob = Color::WHITE;
        p.knob_on = Color::WHITE;
        p.surface_base = c(SILVER_2);
        p.surface_weak = c(GROUND);
        p.surface_raised = c(GROUND);
        p.surface_raised_base = c(GROUND);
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
    // list). The kit's own controls use the rest; the screens use no `lg`. Each step is raised
    // together so the scale stays strictly increasing (`xl` 12 over `lg` 10); the kit reads `xl`
    // only for an extra-large button, which no screen has, and a sheet, which floors it at 16.
    k.radius.md += 2.0;
    k.radius.lg += 2.0;
    k.radius.xl += 2.0;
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
        k.c.layer_01 = c(FRAME_DARK_1);
        k.c.layer_02 = c(FRAME_DARK_2);
        k.c.surface_base = c(FRAME_DARK_2);
        k.c.surface_weak = c(FRAME_DARK_1);
    } else {
        k.c.border_muted = c(FRAME_LINE_LIGHT);
        k.c.text_base = c(INK);
        // The selected row and hover, kept silver rather than the derived blue.
        k.c.layer_01 = c(FRAME_LIGHT_1);
        k.c.layer_02 = c(FRAME_LIGHT_2);
        k.c.surface_base = c(FRAME_LIGHT_2);
        k.c.surface_weak = c(FRAME_LIGHT_1);
    }
    k.radius = inner.radius;
    k
}

/// `style` in the display face.
pub fn display(style: TextStyle) -> TextStyle {
    TextStyle { family: DISPLAY, ..style }
}

// The type scale. Text is the kit's styles and nothing else: `ty.small` 11 (a field's or a
// metric's name, `ui::label`), `ty.mono` 12 (anything a machine reads), `ty.ui` / `ty.text_small`
// 13 (reading text, a row's name and its detail, `ui::faint`), `ty.body` 14 (a chat turn, About's
// tagline) and `title_style` 16. Above that are the display sizes in Jost, [`display_size`]: a
// figure sits at the title's size, and two larger steps are for a run's headline and the names.

/// The display sizes above the text styles, each a step of about one and a half.
pub mod display_size {
    /// A figure in a table or a card (a rate, a count): the title's size, so it lines up with it.
    pub const FIGURE: f32 = 16.0;
    /// A headline in words (a run's Δ when it has no number) and the sidebar's wordmark.
    pub const LARGE: f32 = 24.0;
    /// The one number a screen is about (a run's Δ) and the app's name on About.
    pub const HERO: f32 = 34.0;
}

/// A screen or card title in Jost.
pub fn title_style(k: &Kit) -> TextStyle {
    let base = k.ty.body_medium;
    TextStyle { family: DISPLAY, size: base.size + 2.0, weight: 450.0, ..base }
}

/// A number at `size` (one of [`display_size`]) in Jost, with tabular figures so columns line up.
pub fn figure(k: &Kit, size: f32) -> TextStyle {
    TextStyle { size, line_height: 0.0, family: DISPLAY, weight: 400.0, ..k.ty.body_medium }.features("'tnum' 1")
}

/// The wordmark's face (Jost light) at `size`, one of [`display_size`]: the sidebar's "mirage"
/// and About's "Mirage".
pub fn wordmark(k: &Kit, size: f32) -> TextStyle {
    TextStyle { family: DISPLAY, size, weight: 300.0, line_height: 0.0, ..k.ty.ui }
}

/// The spacing scale: every gap, padding and margin is one of these. `HAIR` only between lines
/// of text that belong together (a row's name and its detail); the rest double up to `L`, then
/// step by half again. The named steps below are layout measures that recur across screens.
pub mod space {
    pub const HAIR: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
    pub const XXL: f32 = 32.0;
    /// Between the sections of a detail pane (Runs, Environments, Connections) and a page's edge.
    pub const SECTION: f32 = L;
    /// Between Settings' titled groups: a step above [`SECTION`], since each group has a title.
    pub const GROUP: f32 = XL;
    /// Between two webs side by side (a fork in Chat, a run's sample pair, a preview).
    pub const COLUMNS: f32 = L;
}

/// The Horizon mark and the wordmark, for the top of the sidebar.
pub fn lockup(k: &Kit) -> El {
    row()
        .key("lockup")
        .gap(space::S)
        .items_center()
        // The kit's sidebar rows inset their text 8, so the mark starts where their names do.
        .px(space::S)
        .pt(space::XS)
        .pb(space::M)
        .child(icon(mark(k.dark), 22.0))
        .child(text("mirage").font(wordmark(k, display_size::LARGE)).color(k.c.text_base))
}

/// The Horizon mark, `docs/mark.svg` itself in light mode (ink and steel) and recoloured light
/// for the dark frame.
fn mark(dark: bool) -> OwnedIcon {
    const SVG: &str = include_str!("../../../docs/mark.svg");
    static LIGHT: OnceLock<OwnedIcon> = OnceLock::new();
    static DARK: OnceLock<OwnedIcon> = OnceLock::new();
    if dark {
        DARK.get_or_init(|| OwnedIcon::svg("mirage-mark-dark", SVG.replace(&hex(INK), "#EEF3F7").replace(&hex(STEEL), "#A9C1D6"))).clone()
    } else {
        LIGHT.get_or_init(|| OwnedIcon::svg("mirage-mark", SVG)).clone()
    }
}

/// `rgb` as the SVG writes it, `#1A2230`.
fn hex(rgb: u32) -> String {
    format!("#{rgb:06X}")
}

/// A fill, text colour and edge.
#[derive(Clone, Copy)]
pub struct Tone {
    pub bg: Color,
    pub fg: Color,
    pub border: Color,
}

/// The tampered web: a solid chip in the text colour (the world above the line), ink in light
/// mode and [`SNOW`] in dark.
pub fn tampered(k: &Kit) -> Tone {
    if k.dark { Tone { bg: c(SNOW), fg: c(GRAPHITE), border: c(SNOW) } } else { Tone { bg: c(INK), fg: c(SURFACE), border: c(INK) } }
}

/// The control web: an outlined steel chip (its reflection), its letters in `STEEL_TEXT`. In dark
/// mode its letters are the pale accent and its edge faint text's grey, a step quieter.
pub fn control(k: &Kit) -> Tone {
    if k.dark { Tone { bg: Color::TRANSPARENT, fg: c(PALE), border: c(FAINT_DARK) } } else { Tone { bg: Color::TRANSPARENT, fg: c(STEEL_TEXT), border: c(STEEL) } }
}

/// Planted pages: a steel-tinted panel, a clear step from `layer_01` and `bg_base` so a planted
/// tool call stands out from the rest. Its colours are used nowhere else, so they stay here.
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

    /// Each radius step is larger than the one before, in both kits, so no two names mean one
    /// corner.
    #[test]
    fn radius_scale_strictly_increases() {
        for dark in [false, true] {
            for r in [content(dark).radius, frame(dark).radius] {
                let steps = [r.xs, r.sm, r.md, r.lg, r.xl];
                assert!(steps.windows(2).all(|w| w[0] < w[1]), "radius scale {steps:?}");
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
