//! Colours, fonts and spacing. Everything visual is decided here, so screens
//! never contain colour values of their own.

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

pub const CONTROL_HEIGHT: f32 = 32.0;
pub const RADIUS: u8 = 6;
pub const CARD_RADIUS: u8 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window background.
    pub base: Color32,
    /// Top bar and navigation rail.
    pub chrome: Color32,
    pub card: Color32,
    /// Buttons and chips on a card.
    pub raised: Color32,
    pub hover: Color32,
    /// Text fields.
    pub field: Color32,
    /// Quiet separating lines; carries no meaning.
    pub line: Color32,
    /// Outline of controls; at least 3:1 against what it sits on.
    pub outline: Color32,
    pub text: Color32,
    pub muted: Color32,
    /// The logo red, brightened so it is readable on dark.
    pub accent: Color32,
    /// Background of the main button.
    pub accent_fill: Color32,
    pub on_accent: Color32,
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

impl Palette {
    pub const STUDIO: Self = Self {
        base: rgb(0x0F_1012),
        chrome: rgb(0x15_161A),
        card: rgb(0x1A_1C21),
        raised: rgb(0x25_282F),
        hover: rgb(0x30_343C),
        field: rgb(0x10_1114),
        line: rgb(0x2A_2D34),
        outline: rgb(0x6C_7380),
        text: rgb(0xF2_F3F5),
        muted: rgb(0xA9_AFBA),
        accent: rgb(0xFF_6B66),
        accent_fill: rgb(0xCC_1F1F),
        on_accent: Color32::WHITE,
        focus: rgb(0xFF_FFFF),
        ok: rgb(0x5B_CB92),
        warn: rgb(0xF2_BD4B),
        bad: rgb(0xFF_7A75),
        info: rgb(0x7D_B8FF),
    };

    pub const HIGH_CONTRAST: Self = Self {
        base: Color32::BLACK,
        chrome: Color32::BLACK,
        card: rgb(0x08_0808),
        raised: rgb(0x1C_1C1C),
        hover: rgb(0x3A_3A3A),
        field: Color32::BLACK,
        line: rgb(0x9A_9A9A),
        outline: rgb(0xFF_FFFF),
        text: Color32::WHITE,
        muted: rgb(0xE2_E2E2),
        accent: rgb(0xFF_9A96),
        accent_fill: rgb(0xFF_9A96),
        on_accent: Color32::BLACK,
        focus: rgb(0xFF_E94A),
        ok: rgb(0x7C_F2B4),
        warn: rgb(0xFF_DC6B),
        bad: rgb(0xFF_A5A1),
        info: rgb(0xA8_D1FF),
    };

    #[must_use]
    pub fn of(ui: &Ui) -> Self {
        ui.data(|d| d.get_temp(palette_id()))
            .unwrap_or(Self::STUDIO)
    }
}

/// Colours that tell people apart. Always shown together with a name or initials.
pub const PEER_COLOURS: [Color32; 8] = [
    rgb(0xFF_8A80),
    rgb(0x7D_B8FF),
    rgb(0xF2_BD4B),
    rgb(0x7E_D6A5),
    rgb(0xC9_A2FF),
    rgb(0x6F_D6DA),
    rgb(0xFF_A8D2),
    rgb(0xC6_CF6A),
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

#[must_use]
pub fn page_title(text: impl Into<String>) -> RichText {
    RichText::new(text).font(strong(22.0))
}
#[must_use]
pub fn card_title(text: impl Into<String>) -> RichText {
    RichText::new(text).font(strong(15.5))
}
#[must_use]
pub fn bold(text: impl Into<String>) -> RichText {
    RichText::new(text).font(strong(14.0))
}
#[must_use]
pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(12.5)
}
#[must_use]
pub fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text).font(FontId::monospace(13.0))
}

/// Registers fonts. With `use_windows_fonts` the standard Windows fonts are used
/// when they can be read; otherwise the ones built into egui.
pub fn install_fonts(ctx: &egui::Context, use_windows_fonts: bool) {
    let mut fonts = FontDefinitions::default();
    let builtin = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut strong = builtin;
    if use_windows_fonts {
        let folder = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
        let folder = Path::new(&folder).join("Fonts");
        let mut load = |file: &str, y_offset_factor: f32| -> Option<String> {
            let bytes = std::fs::read(folder.join(file)).ok()?;
            let tweak = FontTweak {
                y_offset_factor,
                ..FontTweak::default()
            };
            let data = Arc::new(FontData::from_owned(bytes).tweak(tweak));
            fonts.font_data.insert(file.to_owned(), data);
            Some(file.to_owned())
        };
        // Segoe sits a little low in its line; the offset centres it next to icons.
        let regular = load("segoeui.ttf", -0.07);
        let semibold = load("seguisb.ttf", -0.07);
        let code = load("consola.ttf", 0.05);
        if let Some(name) = &regular {
            strong.insert(0, name.clone());
        }
        if let Some(name) = semibold {
            strong.insert(0, name);
        }
        for (family, name) in [
            (FontFamily::Proportional, regular),
            (FontFamily::Monospace, code),
        ] {
            if let Some(name) = name {
                fonts.families.entry(family).or_default().insert(0, name);
            }
        }
    }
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
    ctx.style_mut_of(Theme::Dark, |style| {
        style.text_styles = [
            (TextStyle::Heading, strong(22.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.animation_time = 0.08;
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.35;
        style.url_in_tooltip = false;

        let spacing = &mut style.spacing;
        spacing.item_spacing = Vec2::new(S2, S2);
        spacing.button_padding = Vec2::new(S3, 6.0);
        spacing.interact_size = Vec2::new(40.0, CONTROL_HEIGHT);
        spacing.icon_width = 18.0;
        spacing.icon_width_inner = 10.0;
        spacing.icon_spacing = S2;
        spacing.combo_width = 120.0;
        spacing.menu_margin = Margin::same(6);
        spacing.window_margin = Margin::same(20);
        spacing.tooltip_width = 320.0;
        spacing.scroll = ScrollStyle {
            bar_width: 8.0,
            floating_width: 4.0,
            floating_allocated_width: 8.0,
            dormant_handle_opacity: 0.5,
            ..ScrollStyle::floating()
        };

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.override_text_color = None;
        v.weak_text_color = Some(p.muted);
        v.panel_fill = p.base;
        v.window_fill = p.card;
        v.window_stroke = Stroke::new(1.0, p.line);
        v.window_corner_radius = CornerRadius::same(CARD_RADIUS);
        v.menu_corner_radius = CornerRadius::same(8);
        let shadow = Shadow {
            offset: [0, 6],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(140),
        };
        v.window_shadow = shadow;
        v.popup_shadow = shadow;
        v.extreme_bg_color = p.field;
        v.text_edit_bg_color = Some(p.field);
        v.faint_bg_color = p.raised.gamma_multiply(0.35);
        v.code.bg_color = p.field;
        v.hyperlink_color = p.info;
        v.warn_fg_color = p.warn;
        v.error_fg_color = p.bad;
        v.selection.bg_fill = p
            .accent_fill
            .gamma_multiply(if high_contrast { 1.0 } else { 0.55 });
        // Also the outline of a focused text field.
        v.selection.stroke = Stroke::new(1.5, if high_contrast { p.focus } else { p.accent });
        v.handle_shape = HandleShape::Circle;
        v.slider_trailing_fill = true;
        v.disabled_alpha = 0.5;
        v.table.header_fill = p.raised;
        v.table.header_stroke = Stroke::new(1.0, p.line);
        v.table.row_stroke = Stroke::new(1.0, p.line);
        v.table.striped = false;
        v.table.hovered_row_fill = Some(p.raised.gamma_multiply(0.6));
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
        v.widgets.hovered = look(p.hover, p.muted, p.text, 1.0);
        // egui uses this one for pressed and for keyboard focus, so the outline is strong.
        v.widgets.active = look(p.hover, p.focus, p.text, 2.0);
        v.widgets.open = look(p.raised, p.outline, p.text, 1.0);
    });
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
            for background in [p.base, p.chrome, p.card, p.raised] {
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
            for background in [p.base, p.chrome, p.card, p.field] {
                assert!(contrast(p.outline, background) >= 3.0);
                assert!(contrast(p.focus, background) >= 3.0);
            }
        }
        for colour in PEER_COLOURS {
            assert!(contrast(colour, Palette::STUDIO.card) >= 4.5);
            assert!(contrast(Color32::BLACK, colour) >= 4.5);
        }
    }

    #[test]
    fn contrast_matches_the_known_extremes() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        assert!((contrast(Color32::RED, Color32::RED) - 1.0).abs() < 0.01);
    }
}
