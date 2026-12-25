//! Colours, fonts and spacing. Everything visual is decided here, so screens
//! never contain colour values of their own.
//!
//! The look comes from the logo: an orange tile with a white and a dark knob, no outlines,
//! no gradients, round line ends. The colours are those of FL Studio, next to which
//! MixerLink stands: the orange, the slate grey and the leaf green of its icon. Orange marks
//! the main action, light orange marks what is chosen, and everything that can be pressed
//! is round.

use crate::motion;
use egui::style::{HandleShape, ScrollStyle, WidgetVisuals};
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Id, Margin,
    RichText, Shadow, Stroke, TextStyle, Theme, Ui, Vec2,
};
use std::path::Path;
use std::sync::Arc;

/// Spacing steps; everything is a multiple of four.
pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S6: f32 = 24.0;

pub const CONTROL_HEIGHT: f32 = 34.0;
/// Text fields, menus and rows. Buttons are fully round instead.
pub const RADIUS: u8 = 9;
/// Large surfaces; close to the corner of the logo tile.
pub const CARD_RADIUS: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window background.
    pub base: Color32,
    /// The navigation, in the orange of the logo tile.
    pub rail: Color32,
    pub on_rail: Color32,
    pub card: Color32,
    /// Buttons on a card, menus and messages.
    pub raised: Color32,
    pub hover: Color32,
    /// Text fields and other places that hold something.
    pub field: Color32,
    /// Quiet separating lines; carries no meaning.
    pub line: Color32,
    /// Outline of surfaces. Invisible in the normal look, where brightness tells them apart.
    pub edge: Color32,
    /// Outline of controls; at least 3:1 against what it sits on.
    pub outline: Color32,
    pub text: Color32,
    pub muted: Color32,
    /// The orange, light enough to be read on every dark surface.
    pub accent: Color32,
    /// Background of the main button: the orange of the logo.
    pub accent_fill: Color32,
    /// Dark, because white letters on this orange are hard to read.
    pub on_accent: Color32,
    /// Background of whatever is switched on or picked from several.
    pub chosen: Color32,
    pub on_chosen: Color32,
    pub focus: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub info: Color32,
}

fn palette_id() -> Id {
    Id::unique("mixerlink-palette")
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// The two colours of the logo besides white.
pub const ORANGE: Color32 = rgb(0xE8_6A17);
pub const SLATE: Color32 = rgb(0x1A_1E22);

impl Palette {
    pub const STUDIO: Self = Self {
        base: rgb(0x1B_1F23),
        rail: ORANGE,
        on_rail: SLATE,
        card: rgb(0x26_2B30),
        raised: rgb(0x38_3F46),
        hover: rgb(0x4A_535B),
        field: rgb(0x13_1619),
        line: rgb(0x39_4148),
        edge: Color32::TRANSPARENT,
        outline: rgb(0x81_8C95),
        text: rgb(0xF5_F7F8),
        muted: rgb(0xB4_BDC4),
        accent: rgb(0xFF_AC61),
        accent_fill: ORANGE,
        on_accent: SLATE,
        chosen: rgb(0xFF_AC61),
        on_chosen: rgb(0x24_1608),
        focus: rgb(0xFF_FFFF),
        ok: rgb(0x9C_D66C),
        warn: rgb(0xF7_D94C),
        bad: rgb(0xFF_8F57),
        info: rgb(0x93_C9F0),
    };

    pub const HIGH_CONTRAST: Self = Self {
        base: Color32::BLACK,
        rail: Color32::BLACK,
        on_rail: Color32::WHITE,
        card: rgb(0x08_0808),
        raised: rgb(0x1C_1C1C),
        hover: rgb(0x3A_3A3A),
        field: Color32::BLACK,
        line: rgb(0x9A_9A9A),
        edge: rgb(0x9A_9A9A),
        outline: rgb(0xFF_FFFF),
        text: Color32::WHITE,
        muted: rgb(0xE2_E2E2),
        accent: rgb(0xFF_B36B),
        accent_fill: rgb(0xFF_B36B),
        on_accent: Color32::BLACK,
        chosen: Color32::WHITE,
        on_chosen: Color32::BLACK,
        focus: rgb(0xFF_E94A),
        ok: rgb(0x7C_F2B4),
        warn: rgb(0xFF_DC6B),
        bad: rgb(0xFF_A070),
        info: rgb(0xA8_D1FF),
    };

    /// True when surfaces are told apart by outlines instead of brightness.
    #[must_use]
    pub fn outlined(&self) -> bool {
        self.edge != Color32::TRANSPARENT
    }

    #[must_use]
    pub fn of(ui: &Ui) -> Self {
        Self::of_ctx(ui.ctx())
    }

    #[must_use]
    pub fn of_ctx(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp(palette_id()))
            .unwrap_or(Self::STUDIO)
    }
}

/// Colours that tell people apart. Always shown together with a name or initials.
pub const PEER_COLOURS: [Color32; 8] = [
    rgb(0xFF_AC61),
    rgb(0x8C_C2FF),
    rgb(0xF5_DD5B),
    rgb(0x8F_DBA8),
    rgb(0xCD_AEFF),
    rgb(0x79_DADA),
    rgb(0xF2_A6DC),
    rgb(0xC3_E068),
];

#[must_use]
pub fn peer_colour(index: u8) -> Color32 {
    PEER_COLOURS
        .get(usize::from(index) % PEER_COLOURS.len())
        .copied()
        .unwrap_or(Color32::GRAY)
}

fn strong_family() -> FontFamily {
    FontFamily::Name("strong".into())
}

#[must_use]
pub fn strong(size: f32) -> FontId {
    FontId::new(size, strong_family())
}

// ---- type scale -----------------------------------------------------------

pub const BODY: f32 = 14.5;
pub const SMALL: f32 = 13.0;
pub const PAGE_TITLE: f32 = 27.0;

#[must_use]
pub fn page_title(text: impl Into<String>) -> RichText {
    RichText::new(text).font(strong(PAGE_TITLE))
}
#[must_use]
pub fn card_title(text: impl Into<String>) -> RichText {
    RichText::new(text).font(strong(17.0))
}
#[must_use]
pub fn bold(text: impl Into<String>) -> RichText {
    RichText::new(text).font(strong(BODY))
}
#[must_use]
pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(SMALL)
}
#[must_use]
pub fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text).font(FontId::monospace(13.0))
}

/// Registers fonts. With `use_windows_fonts` the fonts that Windows brings along are used
/// when they can be read; otherwise the ones built into egui.
///
/// Bahnschrift is drawn after the DIN letters found on mixers and other hardware. Segoe
/// follows it for the writing systems that Bahnschrift does not know.
pub fn install_fonts(ctx: &egui::Context, use_windows_fonts: bool) {
    const LOWER: f32 = 0.08;
    let mut fonts = FontDefinitions::default();
    let builtin = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut regular_family = Vec::new();
    let mut strong = Vec::new();
    if use_windows_fonts {
        let folder = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
        let folder = Path::new(&folder).join("Fonts");
        let read = |file: &str| std::fs::read(folder.join(file)).ok();
        let mut add = |name: &str, bytes: Vec<u8>, y_offset_factor: f32, weight: Option<f32>| {
            let mut tweak = FontTweak {
                y_offset_factor,
                ..FontTweak::default()
            };
            if let Some(weight) = weight {
                tweak.coords.push(b"wght", weight);
            }
            let data = Arc::new(FontData::from_owned(bytes).tweak(tweak));
            fonts.font_data.insert(name.to_owned(), data);
            name.to_owned()
        };
        // One file holds all weights. Its letters sit high in their line; this centres
        // them next to icons. 350 is a little lighter than "regular", because light text
        // on a dark ground looks bolder than it is.
        if let Some(bytes) = read("bahnschrift.ttf") {
            regular_family.push(add("bahnschrift", bytes.clone(), LOWER, Some(350.0)));
            strong.push(add("bahnschrift-strong", bytes, LOWER, Some(620.0)));
        }
        // Segoe sits a little low in its line; the offset centres it next to icons.
        if let Some(bytes) = read("seguisb.ttf") {
            strong.push(add("segoe-strong", bytes, -0.07, None));
        }
        if let Some(bytes) = read("segoeui.ttf") {
            let segoe = add("segoe", bytes, -0.07, None);
            regular_family.push(segoe.clone());
            strong.push(segoe);
        }
        if let Some(bytes) = read("consola.ttf") {
            let code = add("consolas", bytes, 0.05, None);
            let family = fonts.families.entry(FontFamily::Monospace).or_default();
            family.insert(0, code);
        }
    }
    regular_family.extend(builtin.iter().cloned());
    strong.extend(builtin);
    fonts
        .families
        .insert(FontFamily::Proportional, regular_family);
    fonts.families.insert(strong_family(), strong);
    ctx.set_fonts(fonts);
}

/// Applies the look. Cheap enough to call when a setting changes, not every frame.
pub fn apply(ctx: &egui::Context, high_contrast: bool) {
    let p = if high_contrast {
        Palette::HIGH_CONTRAST
    } else {
        Palette::STUDIO
    };
    ctx.data_mut(|d| d.insert_temp(palette_id(), p));
    ctx.set_theme(Theme::Dark);
    // Asked before the style is locked for writing: asking inside would wait forever.
    let animation_time = if motion::enabled(ctx) {
        motion::MOVE
    } else {
        0.0
    };
    ctx.style_mut_of(Theme::Dark, |style| {
        style.text_styles = [
            (TextStyle::Heading, strong(PAGE_TITLE)),
            (TextStyle::Body, FontId::proportional(BODY)),
            (TextStyle::Button, FontId::proportional(BODY)),
            (TextStyle::Small, FontId::proportional(SMALL)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.animation_time = animation_time;
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.35;
        style.url_in_tooltip = false;

        let spacing = &mut style.spacing;
        spacing.item_spacing = Vec2::new(S2, S2);
        spacing.button_padding = Vec2::new(S3, 7.0);
        spacing.interact_size = Vec2::new(40.0, CONTROL_HEIGHT);
        spacing.icon_width = 16.0;
        spacing.icon_width_inner = 10.0;
        spacing.icon_spacing = S2;
        spacing.combo_width = 120.0;
        spacing.combo_height = 280.0;
        spacing.menu_margin = Margin::same(6);
        spacing.menu_spacing = 6.0;
        spacing.window_margin = Margin::same(24);
        spacing.tooltip_width = 320.0;
        spacing.slider_width = 180.0;
        spacing.slider_rail_height = 6.0;
        spacing.scroll = ScrollStyle {
            bar_width: 8.0,
            floating_width: 4.0,
            floating_allocated_width: 8.0,
            dormant_handle_opacity: 0.35,
            ..ScrollStyle::floating()
        };

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.override_text_color = None;
        v.weak_text_color = Some(p.muted);
        v.panel_fill = p.base;
        v.window_fill = p.raised;
        v.window_stroke = Stroke::new(1.0, p.edge);
        v.window_corner_radius = CornerRadius::same(CARD_RADIUS);
        v.menu_corner_radius = CornerRadius::same(12);
        let shadow = Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(120),
        };
        v.window_shadow = shadow;
        v.popup_shadow = shadow;
        v.extreme_bg_color = p.field;
        v.text_edit_bg_color = Some(p.field);
        v.faint_bg_color = p.card;
        v.code.bg_color = p.field;
        v.hyperlink_color = p.info;
        v.warn_fg_color = p.warn;
        v.error_fg_color = p.bad;
        // Marked text and the picked entry of a menu.
        v.selection.bg_fill = if high_contrast {
            p.hover
        } else {
            mix(p.raised, p.accent_fill, 0.5)
        };
        // Also the outline of a focused text field.
        v.selection.stroke = Stroke::new(2.0, if high_contrast { p.focus } else { p.accent });
        v.handle_shape = HandleShape::Circle;
        v.slider_trailing_fill = true;
        // Only `Btn` is ever disabled, and it draws that state itself.
        v.disabled_alpha = 1.0;
        v.table.header_fill = p.base;
        v.table.header_stroke = Stroke::new(1.0, p.line);
        v.table.row_stroke = Stroke::new(1.0, mix(p.base, p.line, 0.6));
        v.table.striped = false;
        v.table.hovered_row_fill = Some(p.card);
        v.table.cell_margin = Margin::symmetric(10, 4);

        let look = |fill: Color32, outline: Color32, text: Color32, width: f32| WidgetVisuals {
            bg_fill: fill,
            weak_bg_fill: fill,
            bg_stroke: Stroke::new(width, outline),
            corner_radius: CornerRadius::same(RADIUS),
            fg_stroke: Stroke::new(1.5, text),
            expansion: 0.0,
        };
        v.widgets.noninteractive = look(p.card, p.line, p.text, 1.0);
        v.widgets.inactive = look(p.field, p.outline, p.text, 1.0);
        v.widgets.hovered = look(p.hover, p.accent, p.text, 1.0);
        // egui uses this one for pressed and for keyboard focus, so the outline is strong.
        v.widgets.active = look(p.hover, p.focus, p.text, 2.0);
        v.widgets.open = look(p.field, p.accent, p.text, 1.5);
    });
}

/// A colour on the way from `a` to `b`.
#[must_use]
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t)
}

/// WCAG contrast ratio between two opaque colours, 1.0 to 21.0.
#[must_use]
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let luminance = |c: Color32| {
        let linear = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_controls_meet_wcag_aa() {
        for p in [Palette::STUDIO, Palette::HIGH_CONTRAST] {
            for background in [p.base, p.card, p.raised, p.field] {
                for (name, colour) in [
                    ("text", p.text),
                    ("muted", p.muted),
                    ("accent", p.accent),
                    ("ok", p.ok),
                    ("warn", p.warn),
                    ("bad", p.bad),
                    ("info", p.info),
                ] {
                    let ratio = contrast(colour, background);
                    assert!(ratio >= 4.5, "{name} {colour:?} on {background:?}: {ratio}");
                }
            }
            assert!(contrast(p.on_accent, p.accent_fill) >= 4.5);
            assert!(contrast(p.on_chosen, p.chosen) >= 4.5);
            assert!(contrast(p.on_rail, p.rail) >= 4.5);
            // The white ring of the logo stands on the navigation.
            assert!(contrast(Color32::WHITE, p.rail) >= 3.0);
            for background in [p.base, p.card, p.field] {
                assert!(contrast(p.outline, background) >= 3.0);
                assert!(contrast(p.focus, background) >= 3.0);
                assert!(contrast(p.chosen, background) >= 3.0);
            }
            assert!(contrast(p.focus, p.rail) >= 3.0);
        }
        for colour in PEER_COLOURS {
            assert!(contrast(colour, Palette::STUDIO.card) >= 4.5);
            assert!(contrast(Color32::BLACK, colour) >= 4.5);
        }
    }

    /// The old look was red; nothing may bring it back. In the normal look every warm colour
    /// is at least as yellow as an orange, which is a hue of 18 degrees or more.
    #[test]
    fn nothing_is_red() {
        for p in [Palette::STUDIO, Palette::HIGH_CONTRAST] {
            let own = [
                p.base,
                p.rail,
                p.on_rail,
                p.card,
                p.raised,
                p.hover,
                p.field,
                p.line,
                p.outline,
                p.text,
                p.muted,
                p.accent,
                p.accent_fill,
                p.on_accent,
                p.chosen,
                p.on_chosen,
                p.focus,
                p.ok,
                p.warn,
                p.bad,
                p.info,
            ];
            for colour in own.into_iter().chain(PEER_COLOURS) {
                let [r, g, b, _] = colour.to_array().map(f32::from);
                let grey = r.max(g).max(b) - r.min(g).min(b) < 12.0;
                let warm = r > g && r > b && g >= b;
                let hue = 60.0 * (g - b) / (r - b).max(1.0);
                assert!(grey || !warm || hue >= 18.0, "{colour:?} has the hue {hue}");
            }
        }
    }

    #[test]
    fn contrast_matches_the_known_extremes() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        assert!((contrast(ORANGE, ORANGE) - 1.0).abs() < 0.01);
    }
}
