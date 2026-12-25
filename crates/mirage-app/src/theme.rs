//! Mirage's look, "Quiet canvas": one flat content surface, a slightly darker sidebar and a lighter
//! float for overlays. Two kits: `content` styles the screens and overlays, `frame` the sidebar.
//! Every kit control takes its look from the kit's tokens and `metrics` here, so no screen styles
//! one itself. The fonts in `assets/fonts` are each under the SIL Open Font License, next to it.

use crate::ui::icons;
use std::sync::OnceLock;

use rune::{Color, El, Family, OwnedIcon, Shadow, TextStyle, icon, row, text};
use rune_kit::{
    BadgeMetrics, ButtonMetrics, BySize, CalloutMetrics, CheckboxColors, CheckboxMetrics, DialogMetrics, FieldMetrics, FocusRingMetrics, IconButtonMetrics, KeybindMetrics, Kit, MenuMetrics,
    PaletteSeed, PopoverMetrics, PopupBackdrop, PopupRowMetrics, ProgressMetrics, RadioLook, SegmentedLook, SegmentedMetrics, SelectMetrics, StateColors, SwitchLook, SwitchMetrics, TextAreaMetrics,
    TooltipAppearance, TooltipStyle,
};

pub const FONTS: &[&[u8]] = &[include_bytes!("../assets/fonts/Geist.ttf"), include_bytes!("../assets/fonts/GeistMono.ttf"), include_bytes!("../assets/fonts/Jost.ttf")];

/// The faces behind `Family::Sans` and `Family::Mono`, so every kit text style follows.
pub const FAMILIES: (&str, &str) = ("Geist", "Geist Mono");

/// For the wordmark and a run's Δ figure, and nothing else.
pub const DISPLAY: Family = Family::Named("Jost");

const TABULAR: &str = "'tnum' 1";

/// One theme's colours, as `0xRRGGBB`.
struct Tones {
    side: u32,
    bg: u32,
    float: u32,
    line: u32,
    line2: u32,
    ink: u32,
    muted: u32,
    faint: u32,
    hover: u32,
    selected: u32,
    side_hover: u32,
    side_selected: u32,
    accent: u32,
    steel: u32,
    steel_text: u32,
    button: u32,
    button_hover: u32,
    button_text: u32,
    planted: u32,
    planted_text: u32,
    ok: u32,
    warn: u32,
    bad: u32,
    yaml_key: u32,
    yaml_string: u32,
    mark: [&'static str; 2],
}

const LIGHT: Tones = Tones {
    side: 0xEDF0F3,
    bg: 0xFBFCFD,
    float: 0xFFFFFF,
    line: 0xE2E7EC,
    line2: 0xC6D0D9,
    ink: 0x1A2230,
    muted: 0x4E5A67,
    faint: 0x5E6A78,
    hover: 0xF0F3F6,
    selected: 0xE6EBF0,
    side_hover: 0xE4E9EE,
    side_selected: 0xD9E0E7,
    accent: 0x3F678C,
    steel: 0x5A7894,
    steel_text: 0x4A6681,
    button: 0x1A2230,
    button_hover: 0x2B3647,
    button_text: 0xFBFCFD,
    planted: 0xDFE9F2,
    planted_text: 0x34506A,
    ok: 0x2B7A4B,
    warn: 0x8A5A0F,
    bad: 0xAB332B,
    yaml_key: 0x4A6681,
    yaml_string: 0x2F6B52,
    mark: ["#1A2230", "#5A7894"],
};

const DARK: Tones = Tones {
    side: 0x121416,
    bg: 0x191B1E,
    float: 0x22252A,
    line: 0x292C31,
    line2: 0x42474F,
    ink: 0xE8EAED,
    muted: 0xABB0B7,
    faint: 0x959AA1,
    hover: 0x202327,
    selected: 0x282B31,
    side_hover: 0x1A1D20,
    side_selected: 0x25282D,
    accent: 0xA3C3DF,
    steel: 0x8199B0,
    steel_text: 0xB3C4D5,
    button: 0xE8EAED,
    button_hover: 0xFFFFFF,
    button_text: 0x17191C,
    planted: 0x27333F,
    planted_text: 0xCFDAE6,
    ok: 0x62BD87,
    warn: 0xD9A555,
    bad: 0xEC8C83,
    yaml_key: 0xA3C3DF,
    yaml_string: 0x9FCDB2,
    mark: ["#EEF3F7", "#A9C1D6"],
};

/// The brand's steel, for the tray's mark.
pub(crate) const STEEL: u32 = LIGHT.steel;

fn tones(dark: bool) -> &'static Tones {
    if dark { &DARK } else { &LIGHT }
}

fn c(rgb: u32) -> Color {
    Color::srgb(rgb)
}

/// The one shadow a float carries: a 1 pt ring and two soft drops.
fn float_shadow(dark: bool) -> Vec<Shadow> {
    let drop = |y: f32, blur: f32, spread: f32, color: Color| Shadow { y, blur, spread, color, ..Shadow::default() };
    if dark {
        vec![Shadow { spread: 1.0, color: Color::WHITE.alpha(0.09), ..Shadow::default() }, drop(16.0, 40.0, -8.0, Color::BLACK.alpha(0.65)), drop(3.0, 10.0, -3.0, Color::BLACK.alpha(0.5))]
    } else {
        let ink = c(LIGHT.ink);
        vec![Shadow { spread: 1.0, color: ink.alpha(0.09), ..Shadow::default() }, drop(12.0, 32.0, -8.0, ink.alpha(0.24)), drop(3.0, 8.0, -3.0, ink.alpha(0.16))]
    }
}

fn ring(width: f32, color: Color) -> Shadow {
    Shadow { spread: width, color, inset: true, ..Shadow::default() }
}

/// The kit both surfaces start from; `surface`, `hover` and `selected` are what differ between them.
fn kit(dark: bool, surface: u32, hover: u32, selected: u32) -> Kit {
    let t = tones(dark);
    let mut k = Kit::from_palette(PaletteSeed { bg: c(surface), fg: c(t.ink), accent: c(t.accent) }).with_fill_fields(true);
    let (ink, primary, button_text) = (c(t.ink), c(t.button), c(t.button_text));
    let state = |fg: u32| StateColors { bg: c(surface), fg: c(fg), border: c(t.line2), icon: c(fg) };
    let p = &mut k.c;
    p.page = c(surface);
    p.bg_base = c(surface);
    p.bg_deep = c(t.side);
    p.layer_01 = c(hover);
    p.layer_02 = c(selected);
    p.layer_03 = c(t.line);
    p.layer_04 = c(t.line2);
    p.bg_inverse = ink;
    p.bg_contrast = primary;
    p.bg_button_neutral = c(selected);
    p.bg_icon_button_contrast = primary;
    p.bg_accent = primary;
    p.submit_fg = button_text;
    p.submit_icon = button_text;
    p.text_base = ink;
    p.text_strong = ink;
    p.text_muted = c(t.muted);
    p.text_weak = c(t.muted);
    p.text_faint = c(t.faint);
    p.text_inverse = button_text;
    p.text_contrast = button_text;
    p.text_invert_strong = button_text;
    p.text_accent = c(t.accent);
    p.icon_base = ink;
    p.icon_muted = c(t.muted);
    p.icon_faint = c(t.faint);
    p.icon_weaker = c(t.faint);
    p.icon_inverse = button_text;
    p.icon_contrast = button_text;
    p.icon_accent = c(t.accent);
    p.border_muted = c(t.line);
    p.border_weak = c(t.line);
    p.border_base = c(t.line2);
    p.border_strong = c(t.steel);
    p.border_hover = c(t.steel);
    p.border_active = c(t.accent);
    p.border_disabled = c(t.line);
    p.border_focus = c(t.accent);
    // Overlays, so a control answers the pointer on whatever fill it has: a plain button comes to
    // the selected fill, a filled one a step past it.
    p.hover = ink.alpha(if dark { 0.07 } else { 0.08 });
    p.pressed = ink.alpha(if dark { 0.18 } else { 0.2 });
    p.contrast_hover = if dark { Color::WHITE } else { Color::WHITE.alpha(0.08) };
    p.contrast_pressed = if dark { Color::BLACK.alpha(0.1) } else { Color::WHITE.alpha(0.16) };
    p.scrim = if dark { Color::BLACK.alpha(0.5) } else { ink.alpha(0.24) };
    p.knob = Color::WHITE;
    p.knob_on = button_text;
    p.success = state(t.ok);
    p.warning = state(t.warn);
    p.danger = state(t.bad);
    p.info = state(t.accent);
    p.surface_base = c(t.line2);
    p.surface_weak = c(hover);
    p.surface_hover = c(selected);
    p.surface_raised = c(t.float);
    p.surface_raised_base = c(t.float);
    p.surface_raised_hover = c(selected);
    p.surface_float = c(t.float);
    p.surface_disabled = c(t.line);
    p.std_border = c(t.steel);
    p.std_icon = c(t.muted);
    p.std_icon_invert = button_text;
    p.std_icon_strong = ink;
    p.std_text = ink;

    let ui = TextStyle::new(13.0, 400.0).lh(20.0).features(TABULAR);
    let small = TextStyle::new(12.0, 400.0).lh(18.0).features(TABULAR);
    let body = TextStyle::new(14.0, 400.0).lh(22.0).features(TABULAR);
    let medium = |s: TextStyle| TextStyle { weight: 500.0, ..s };
    k.ty.ui = ui;
    k.ty.ui_medium = medium(ui);
    k.ty.ui_compact = ui.lh(16.0);
    k.ty.small = small.lh(16.0);
    k.ty.small_medium = medium(small.lh(16.0));
    k.ty.body = body;
    k.ty.body_medium = medium(body);
    k.ty.text_small = ui;
    k.ty.text_small_medium = medium(ui);
    k.ty.text_xsmall = small;
    k.ty.text_xsmall_medium = medium(small);
    k.ty.mono = TextStyle::new(12.0, 400.0).mono().lh(18.0).features(TABULAR);

    k.radius = rune_kit::Radius { xs: 3.0, sm: radius::CHIP, md: radius::CONTROL, lg: radius::POPUP, xl: radius::DIALOG };

    // Flat: a float's shadow is the only one, and each ring is the colour its control names.
    let g = &mut k.glyph;
    (g.check, g.chevron_down, g.chevron_up, g.caret_right) = (&icons::CHECK, &icons::DOWN, &icons::UP, &icons::RIGHT);
    (g.close, g.copy, g.search) = (&icons::CLOSE, &icons::COPY, &icons::SEARCH);
    k.ring = None;
    let float = float_shadow(dark);
    k.elevation.raised = Vec::new();
    k.elevation.floating = float.clone();
    k.elevation.overlay = float.clone();
    k.elevation.md = float;
    k.elevation.button_neutral = Vec::new();
    k.elevation.button_contrast = Vec::new();
    k.elevation.elements = Vec::new();
    k.elevation.switch_off = Vec::new();
    k.elevation.switch_on = Vec::new();
    k.elevation.knob = vec![Shadow { y: 1.0, blur: 2.0, color: Color::BLACK.alpha(0.2), ..Shadow::default() }];
    k.elevation = k.elevation.clone().with_input(vec![ring(1.0, c(t.line2))]);

    let button = |height: f32, padding_x: f32, radius: f32, icon: f32| ButtonMetrics { height, padding_x, radius, icon };
    let icon_button = |size: f32, radius: f32, icon: f32| IconButtonMetrics { size, radius, icon };
    let (menu, popover) = (MenuMetrics::kit(&k), PopoverMetrics::kit(&k));
    let (button_fill, button_ink) = (c(t.button), c(t.button_text));
    let m = &mut k.metrics;
    m.button = Some(BySize {
        mini: button(18.0, 6.0, radius::CHIP, 12.0),
        small: button(22.0, 7.0, radius::CHIP, 14.0),
        regular: button(size::CONTROL, 9.0, radius::CONTROL, 16.0),
        large: button(size::ROW, 10.0, radius::CONTROL, 16.0),
        extra_large: button(36.0, 14.0, radius::CONTROL, 16.0),
    });
    m.icon_button = Some(BySize {
        mini: icon_button(18.0, radius::CHIP, 12.0),
        small: icon_button(22.0, radius::CHIP, 14.0),
        regular: icon_button(size::CONTROL, radius::CONTROL, 16.0),
        large: icon_button(size::ROW, radius::CONTROL, 16.0),
        extra_large: icon_button(36.0, radius::CONTROL, 18.0),
    });
    m.focus_ring = Some(FocusRingMetrics { width: 2.0, offset: 1.0 });
    m.field = Some(FieldMetrics { height: size::ROW, large_height: 32.0, padding_x: 9.0, radius: radius::CONTROL, focus_width: 2.0, focus_offset: -1.0 });
    m.text_area = Some(TextAreaMetrics { style: ui, padding: 8.0 });
    m.segmented = Some(SegmentedMetrics { height: size::CONTROL, padding_x: 9.0, radius: radius::CONTROL, inset: 0.0, gap: 0.0 });
    m.segmented_look = Some(SegmentedLook {
        track_fill: Color::TRANSPARENT,
        track_border_width: 0.0,
        track_border_color: Color::TRANSPARENT,
        indicator_fill: c(selected),
        indicator_border_width: 0.0,
        indicator_border_color: Color::TRANSPARENT,
        active_ink: ink,
        inactive_ink: c(t.muted),
        flat: true,
    });
    let switch = SwitchMetrics { track_width: 30.0, track_height: 18.0, knob_width: 14.0, knob_height: 14.0, inset: 2.0 };
    m.switch = Some(BySize { mini: switch, small: switch, regular: switch, large: switch, extra_large: switch });
    m.switch_look = Some(SwitchLook { sheen: false, knob_depth: false, track_border: 0.0, track_border_off: Color::TRANSPARENT, track_border_on: Color::TRANSPARENT });
    m.checkbox = Some(CheckboxColors {
        fill: button_fill,
        border: button_fill,
        mark: button_ink,
        unchecked_fill: Some(Color::TRANSPARENT),
        unchecked_border: Some(c(t.steel)),
        size: 15.0,
        radius: radius::CHIP,
        border_width: 1.0,
    });
    m.checkbox_metrics = Some(CheckboxMetrics { gap: 8.0, text_gap: 0.0, label_line_height: 24.0, description_line_height: 18.0 });
    m.radio_look = Some(RadioLook {
        size: 15.0,
        dot_size: 5.0,
        sheen: false,
        dot_depth: false,
        border_width: 1.0,
        unchecked_fill: Some(Color::TRANSPARENT),
        unchecked_border: Some(c(t.steel)),
        checked_fill: Some(button_fill),
        checked_border: Some(button_fill),
        dot_fill: Some(button_ink),
    });
    m.progress = Some(ProgressMetrics { height: 3.0, border_width: 0.0, track_radius: 2.0, fill_radius: 2.0 });
    m.keybind = Some(KeybindMetrics {
        height: 17.0,
        padding_x: 4.0,
        radius: radius::CHIP,
        border_width: 1.0,
        border_color: c(t.line2),
        label: TextStyle::new(11.0, 500.0).lh(17.0).features(TABULAR),
        fill: Some(Color::TRANSPARENT),
        text_color: Some(c(t.muted)),
    });
    m.badge = Some(BadgeMetrics { height: size::CHIP, padding_x: 6.0, radius: radius::CHIP, border_width: 1.0 });
    m.callout = Some(CalloutMetrics { padding_x: 0.0, padding_y: 2.0, gap: 8.0, radius: 0.0, border_width: 0.0, neutral_fill: Some(Color::TRANSPARENT), neutral_border: Some(Color::TRANSPARENT) });
    m.dialog = Some(DialogMetrics {
        radius: radius::DIALOG,
        padding: 24.0,
        title: Some(TextStyle::new(15.0, 600.0).lh(22.0).features(TABULAR)),
        fill: Some(c(t.float)),
        border_width: 0.0,
        border_color: None,
        close_button_size: None,
    });
    m.popup_row = Some(PopupRowMetrics { height: size::ROW, radius: 5.0, selected_fill: Some(c(t.selected)) });
    m.menu = Some(MenuMetrics { padding: 5.0, standard_padding: 5.0, separator_above: 5.0, separator_below: 5.0, fill: Some(c(t.float)), selected_fill: Some(c(t.selected)), ..menu });
    m.popover = Some(PopoverMetrics { border_width: 0.0, ..popover });
    m.select = Some(SelectMetrics { chevron: 12.0, chevron_box: 16.0 });
    m.popup_backdrop = Some(PopupBackdrop::tinted(0.0, c(t.float)));
    m.divider_thickness = Some(1.0);
    k
}

pub fn content(dark: bool) -> Kit {
    let t = tones(dark);
    kit(dark, t.bg, t.hover, t.selected)
}

/// The sidebar's kit: its own surface, and a hover and a selected fill a step deeper than the
/// content's, so a row reads on the darker ground.
pub fn frame(dark: bool) -> Kit {
    let t = tones(dark);
    let mut k = kit(dark, t.side, t.side_hover, t.side_selected);
    let ink = c(t.ink);
    k.c.hover = ink.alpha(if dark { 0.04 } else { 0.045 });
    k.c.pressed = ink.alpha(if dark { 0.1 } else { 0.11 });
    k.c.bg_button_neutral = c(t.side_selected);
    k
}

/// What `SplitView` reads: the sidebar's colour behind everything, the content's in the main pane,
/// one hairline between them, and the sidebar's controls for its toggle.
pub fn shell(dark: bool) -> Kit {
    let t = tones(dark);
    let mut k = frame(dark);
    k.c.bg_base = c(t.bg);
    k
}

pub mod radius {
    /// Controls and rows.
    pub const CONTROL: f32 = 6.0;
    /// Chips and keycaps.
    pub const CHIP: f32 = 4.0;
    /// Menus and popovers.
    pub const POPUP: f32 = 10.0;
    /// Dialogs and the palette.
    pub const DIALOG: f32 = 12.0;
}

pub mod size {
    /// Buttons, tabs and segmented choices.
    pub const CONTROL: f32 = 26.0;
    /// Rows and fields.
    pub const ROW: f32 = 28.0;
    pub const CHIP: f32 = 18.0;
    pub const ICON: f32 = 16.0;
    /// The title band, and the sidebar's above its lockup.
    pub const BAND: f32 = 48.0;
    /// A tools row under the band, and a disclosure's head.
    pub const TOOLS: f32 = 36.0;
    pub const FOLD: f32 = 36.0;
    /// Content's inset from the main column's sides.
    pub const INSET: f32 = 32.0;
    /// A rail section's label column, and the gap to its content.
    pub const RAIL: f32 = 136.0;
    pub const RAIL_GAP: f32 = 24.0;
    /// Above and below a rail section.
    pub const RAIL_PAD: f32 = 18.0;
    /// A page of rail sections is no wider.
    pub const PAGE: f32 = 1120.0;
    /// A page of settings is no wider, so a control stays near the words it is for.
    pub const FORM: f32 = 840.0;
    /// What a form row says under a setting's name wraps no wider.
    pub const NOTE: f32 = 560.0;
    /// A column of text to read, a chat before its fork, is no wider.
    pub const READING: f32 = 720.0;
    /// A dialog field's label column, and the gap to its control.
    pub const LABEL: f32 = 96.0;
    pub const LABEL_GAP: f32 = 12.0;
    pub const SIDEBAR: f32 = 224.0;
}

/// Every gap, padding and margin is one of these. `HAIR` only between lines of text that belong
/// together.
pub mod space {
    pub const HAIR: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
    pub const XXL: f32 = 32.0;
    pub const SECTION: f32 = L;
    pub const GROUP: f32 = XL;
    pub const COLUMNS: f32 = L;
}

pub mod display_size {
    pub const FIGURE: f32 = 16.0;
    pub const LARGE: f32 = 24.0;
    pub const HERO: f32 = 40.0;
    pub const WORDMARK: f32 = 23.0;
    /// A run's Δ, and the unit after it.
    pub const DELTA: f32 = 60.0;
    pub const DELTA_UNIT: f32 = 26.0;
}

/// Weight 600: a dialog's title, bold in a transcript.
pub fn strong(k: &Kit) -> TextStyle {
    TextStyle { weight: 600.0, ..k.ty.ui }
}

/// 12/16: a sidebar section's head, a table's head.
pub fn head(k: &Kit) -> TextStyle {
    k.ty.small
}

/// A chip's letters.
pub fn chip(k: &Kit) -> TextStyle {
    TextStyle { size: 11.5, weight: 500.0, line_height: size::CHIP, ..k.ty.ui }
}

/// The YAML editor's text.
pub fn editor(k: &Kit) -> TextStyle {
    TextStyle { size: 12.5, line_height: 20.0, ..k.ty.mono }
}

/// A number set large in the interface's own face.
pub fn figure(k: &Kit, size: f32) -> TextStyle {
    TextStyle { size, line_height: 0.0, ..k.ty.ui_medium }
}

/// A run's Δ figure.
pub fn delta(k: &Kit, size: f32) -> TextStyle {
    TextStyle { family: DISPLAY, size, weight: 300.0, line_height: 0.0, tracking: -0.03 * size, ..k.ty.ui }
}

pub fn wordmark(k: &Kit, size: f32) -> TextStyle {
    TextStyle { family: DISPLAY, size, weight: 300.0, line_height: 0.0, tracking: -0.01 * size, ..k.ty.ui }
}

/// A composer's text: the transcript's 14/22 in a borderless text area, where the kit's own is a
/// field's 13/20 with its padding.
pub fn composer(k: &Kit) -> Kit {
    let mut k = k.clone();
    k.metrics.text_area = Some(TextAreaMetrics { style: k.ty.body, padding: 0.0 });
    k
}

/// The kit for a select that reads as plain words beside other controls: the kit sets an inline
/// select's value in medium, as a button's label.
pub fn plain_select(k: &Kit) -> Kit {
    let mut k = k.clone();
    k.ty.ui_medium = k.ty.ui;
    k
}

/// A float's fill: a menu, a dialog, a popover, a tooltip.
pub fn float(k: &Kit) -> Color {
    c(tones(k.dark).float)
}

/// The primary button's fill under the pointer.
pub fn button_hover(k: &Kit) -> Color {
    c(tones(k.dark).button_hover)
}

/// Steel for a line: the control ring, a field's ring under the pointer.
pub fn steel(k: &Kit) -> Color {
    c(tones(k.dark).steel)
}

/// The kit tooltip's look, which `El::help` takes too (`Cx::help_look`).
pub fn tooltip(k: &Kit) -> TooltipStyle {
    TooltipStyle::from_kit(k, TooltipAppearance::Compact).fill(float(k)).radius(radius::CONTROL).padding(8.0, 4.0).max_width(300.0).font(k.ty.text_xsmall).ink(k.c.text_base)
}

/// How every `El::help` is drawn: the tooltip's look, with a command's keys in the app's caps.
pub fn help_look(k: &Kit) -> rune::HelpLook {
    let cap = TextStyle { size: 11.0, line_height: 17.0, ..chip(k) };
    tooltip(k).help_look().keycaps(k.c.layer_02, k.c.text_muted, cap, false).keycap_shape(17.0, 4.0, radius::CHIP, 3.0, 8.0).keycap_icon(rune::HelpKey::modifier_icon)
}

/// YAML's key, string and comment colours.
pub fn yaml(k: &Kit) -> [Color; 3] {
    let t = tones(k.dark);
    [c(t.yaml_key), c(t.yaml_string), c(t.faint)]
}

pub fn lockup(k: &Kit) -> El {
    row().key("lockup").gap(9.0).items_center().h(32.0).px(space::S).child(icon(mark(k.dark), 20.0)).child(text("mirage").font(wordmark(k, display_size::WORDMARK)).color(k.c.text_base))
}

fn mark(dark: bool) -> OwnedIcon {
    const SVG: &str = include_str!("../../../docs/mark.svg");
    static LIGHT_MARK: OnceLock<OwnedIcon> = OnceLock::new();
    static DARK_MARK: OnceLock<OwnedIcon> = OnceLock::new();
    if dark {
        DARK_MARK.get_or_init(|| OwnedIcon::svg("mirage-mark-dark", SVG.replace(LIGHT.mark[0], DARK.mark[0]).replace(LIGHT.mark[1], DARK.mark[1]))).clone()
    } else {
        LIGHT_MARK.get_or_init(|| OwnedIcon::svg("mirage-mark", SVG)).clone()
    }
}

#[derive(Clone, Copy)]
pub struct Tone {
    pub bg: Color,
    pub fg: Color,
    pub border: Color,
}

pub fn tampered(k: &Kit) -> Tone {
    let t = tones(k.dark);
    Tone { bg: c(t.button), fg: c(t.button_text), border: c(t.button) }
}

pub fn control(k: &Kit) -> Tone {
    let t = tones(k.dark);
    Tone { bg: Color::TRANSPARENT, fg: c(t.steel_text), border: c(t.steel) }
}

pub fn planted(k: &Kit) -> Tone {
    let t = tones(k.dark);
    Tone { bg: c(t.planted), fg: c(t.planted_text), border: c(t.planted) }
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

    #[test]
    fn the_docs_dark_mode_is_the_apps() {
        let hex = |rgb: u32| format!("#{rgb:06x}");
        let css = include_str!("../../../docs/style.css");
        let block = css.split_once("html.dark {").and_then(|(_, rest)| rest.split_once('}')).expect("the dark block").0;
        let t = &DARK;
        let tones =
            [("page", t.bg), ("ink", t.ink), ("ink-2", t.muted), ("slate", t.faint), ("line", t.line), ("steel", t.steel), ("steel-ink", t.steel_text), ("surface", t.hover), ("sea", t.selected)];
        let said: Vec<&str> = block.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let ours: Vec<String> = tones.iter().map(|(name, tone)| format!("--mirage-{name}: {};", hex(*tone))).collect();
        assert_eq!(said, ours);
        let json: serde_json::Value = serde_json::from_str(include_str!("../../../docs/docs.json")).unwrap();
        assert_eq!(json["background"]["color"]["dark"], hex(t.bg).to_uppercase());
        assert_eq!(json["colors"]["light"], hex(t.steel_text).to_uppercase(), "the docs' accent in dark mode");
    }

    #[test]
    fn text_reads_on_every_surface_in_both_themes() {
        for dark in [false, true] {
            let theme = if dark { "dark" } else { "light" };
            let t = tones(dark);
            let rest = [("content", t.bg), ("float", t.float), ("hover", t.hover)];
            let on_content = [("content", t.bg), ("float", t.float), ("hover", t.hover), ("selected", t.selected)];
            let read = |what: &str, fg: u32, surfaces: &[(&str, u32)], floor: f32| {
                for (surface, bg) in surfaces {
                    let r = contrast(c(fg), c(*bg));
                    assert!(r >= floor, "{theme} {what} on {surface}: {r:.2}:1");
                }
            };
            for (what, fg) in [("ink", t.ink), ("muted", t.muted), ("faint", t.faint), ("accent", t.accent), ("steel text", t.steel_text), ("yaml key", t.yaml_key), ("yaml string", t.yaml_string)] {
                read(what, fg, &on_content, 4.5);
            }
            // A status colour is a word on a row at rest or under the pointer, and a mark on a selected one.
            for (what, fg) in [("ok", t.ok), ("warn", t.warn), ("bad", t.bad)] {
                read(what, fg, &rest, 4.5);
                read(what, fg, &[("selected", t.selected), ("sidebar", t.side), ("sidebar selected", t.side_selected)], 3.0);
            }
            for (what, fg) in [("ink", t.ink), ("muted", t.muted)] {
                read(what, fg, &[("sidebar", t.side), ("sidebar hover", t.side_hover), ("sidebar selected", t.side_selected)], 4.5);
            }
            // Faint is the sidebar's heads and a row's second word, never on its selected row.
            read("faint", t.faint, &[("sidebar", t.side), ("sidebar hover", t.side_hover)], 4.5);
            // A line that says something by itself (a field's ring, the control chip's, a focus ring) needs 3:1.
            for (what, fg) in [("steel line", t.steel), ("accent line", t.accent)] {
                read(what, fg, &on_content, 3.0);
            }
            assert!(contrast(c(t.faint), c(t.bg)) < contrast(c(t.muted), c(t.bg)), "faint is a step below muted");
            assert!(contrast(c(t.planted_text), c(t.planted)) >= 4.5, "{theme} planted");
            assert!(contrast(c(t.button_text), c(t.button)) >= 4.5, "{theme} tampered and the primary button");
            assert!(contrast(c(t.button_text), c(t.button_hover)) >= 4.5, "{theme} the primary button under the pointer");
            assert!(contrast(c(t.bg), c(t.bad)) >= 4.5, "{theme} the danger button's label");
        }
    }

    #[test]
    fn each_kit_carries_its_surfaces() {
        for dark in [false, true] {
            let (t, content, frame, shell) = (tones(dark), content(dark), frame(dark), shell(dark));
            assert_eq!((content.c.page, content.c.bg_base), (c(t.bg), c(t.bg)), "one flat content surface");
            assert_eq!((content.c.layer_01, content.c.layer_02), (c(t.hover), c(t.selected)));
            assert_eq!((frame.c.page, frame.c.layer_01, frame.c.layer_02), (c(t.side), c(t.side_hover), c(t.side_selected)));
            assert_eq!((shell.c.bg_deep, shell.c.bg_base, shell.c.border_muted), (c(t.side), c(t.bg), c(t.line)));
            assert_eq!(float(&content), c(t.float));
        }
    }

    #[test]
    fn radius_scale_strictly_increases() {
        for dark in [false, true] {
            for r in [content(dark).radius, frame(dark).radius] {
                let steps = [r.xs, r.sm, r.md, r.lg, r.xl];
                assert!(steps.windows(2).all(|w| w[0] < w[1]), "radius scale {steps:?}");
            }
        }
    }

    #[test]
    fn every_interface_style_sets_tabular_figures() {
        let k = content(false);
        let t = k.ty;
        for style in [
            t.ui,
            t.ui_medium,
            t.ui_compact,
            t.small,
            t.small_medium,
            t.body,
            t.body_medium,
            t.text_small,
            t.text_small_medium,
            t.text_xsmall,
            t.text_xsmall_medium,
            t.mono,
            strong(&k),
            head(&k),
            chip(&k),
            editor(&k),
        ] {
            assert_eq!(style.features, TABULAR);
        }
    }
}
