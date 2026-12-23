//! Building blocks shared by all screens.

use crate::icons::{self, Icon};
use crate::theme::{self, CARD_RADIUS, CONTROL_HEIGHT, Palette, RADIUS, S1, S2, S3, S4};
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Galley, InnerResponse, Label, Layout,
    Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextEdit, TextFormat, Ui, Vec2,
    Widget, WidgetInfo, pos2, vec2,
};
use mixerlink_app::api::HealthState;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::text::is_forbidden_char;
use std::sync::Arc;

/// Longest text from another person that is ever laid out, in characters.
const MAX_SHOWN: usize = 300;

/// Makes any text safe to show: no control or direction-changing characters, bounded length.
#[must_use]
pub fn safe(text: &str) -> String {
    let mut out: String = text
        .chars()
        .filter(|c| !is_forbidden_char(*c))
        .take(MAX_SHOWN)
        .collect();
    if text.chars().nth(MAX_SHOWN).is_some() {
        out.push('…');
    }
    out
}

/// One line of text that ends in `…` when it does not fit.
pub fn one_line(ui: &Ui, text: &str, font: FontId, colour: Color32, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, colour));
    job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

pub fn icon(ui: &mut Ui, icon: Icon, size: f32, colour: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    icons::paint(ui.painter(), rect, icon, colour);
    response
}

// ---- text -----------------------------------------------------------------

/// Quiet explanatory text that wraps.
pub fn muted(ui: &mut Ui, text: impl Into<String>) -> Response {
    let colour = Palette::of(ui).muted;
    ui.add(Label::new(RichText::new(text).color(colour)).wrap())
}

pub fn muted_small(ui: &mut Ui, text: impl Into<String>) -> Response {
    let colour = Palette::of(ui).muted;
    ui.add(Label::new(theme::small(text).color(colour)).wrap())
}

/// One line that is cut with `…`; hovering shows everything.
pub fn cut(ui: &mut Ui, text: impl Into<RichText>) -> Response {
    ui.add(Label::new(text.into()).truncate())
}

/// A word with a dotted underline that explains itself on hover.
pub fn explained(ui: &mut Ui, word: &str, meaning: &str) -> Response {
    let colour = Palette::of(ui).muted;
    let response = ui.add(Label::new(theme::small(word).color(colour)).sense(Sense::hover()));
    let r = response.rect;
    let y = r.bottom().min(r.center().y + 9.0);
    ui.painter().extend(egui::Shape::dashed_line(
        &[pos2(r.left(), y), pos2(r.right(), y)],
        Stroke::new(1.0, colour),
        2.0,
        2.0,
    ));
    response.on_hover_text(meaning)
}

// ---- buttons --------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Primary,
    Normal,
    Quiet,
    Danger,
}

/// The only button type in the program.
#[derive(Debug, Clone)]
pub struct Btn<'a> {
    label: &'a str,
    icon: Option<Icon>,
    kind: Kind,
    selected: Option<bool>,
    icon_only: bool,
    small: bool,
    large: bool,
    full_width: bool,
}

impl<'a> Btn<'a> {
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            icon: None,
            kind: Kind::Normal,
            selected: None,
            icon_only: false,
            small: false,
            large: false,
            full_width: false,
        }
    }
    #[must_use]
    pub const fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    /// The one main action of a card.
    #[must_use]
    pub const fn primary(mut self) -> Self {
        self.kind = Kind::Primary;
        self
    }
    #[must_use]
    pub const fn quiet(mut self) -> Self {
        self.kind = Kind::Quiet;
        self
    }
    #[must_use]
    pub const fn danger(mut self) -> Self {
        self.kind = Kind::Danger;
        self
    }
    /// Shows only the icon; the label becomes the tooltip and the screen-reader text.
    #[must_use]
    pub const fn icon_only(mut self) -> Self {
        self.icon_only = true;
        self
    }
    #[must_use]
    pub const fn small(mut self) -> Self {
        self.small = true;
        self
    }
    #[must_use]
    pub const fn large(mut self) -> Self {
        self.large = true;
        self
    }
    #[must_use]
    pub const fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }
    /// Turns the button into an on/off choice, for example a filter.
    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }
}

impl Widget for Btn<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui);
        let on = self.selected == Some(true);
        let (fill, outline, text) = match self.kind {
            _ if on => (p.accent_fill.gamma_multiply(0.35), p.accent, p.text),
            Kind::Primary => (p.accent_fill, p.accent_fill, p.on_accent),
            Kind::Normal => (p.raised, p.line, p.text),
            Kind::Quiet => (Color32::TRANSPARENT, Color32::TRANSPARENT, p.muted),
            Kind::Danger => (Color32::TRANSPARENT, p.bad, p.bad),
        };
        let height = match (self.small, self.large) {
            (true, _) => 28.0,
            (_, true) => 38.0,
            _ => CONTROL_HEIGHT,
        };
        let pad = if self.icon_only { S2 } else { S3 };
        let icon_size = 16.0;
        let icon_space = match self.icon {
            Some(_) if self.icon_only => icon_size,
            Some(_) => icon_size + 6.0,
            None => 0.0,
        };
        let limit = ui.max_rect().width();
        let galley = (!self.icon_only).then(|| {
            let font = if self.kind == Kind::Primary {
                theme::strong(14.0)
            } else {
                FontId::proportional(if self.small { 13.0 } else { 14.0 })
            };
            one_line(ui, self.label, font, text, limit - 2.0 * pad - icon_space)
        });
        let content = icon_space + galley.as_ref().map_or(0.0, |g| g.size().x);
        let width = if self.full_width {
            ui.available_width()
        } else if self.icon_only {
            height
        } else {
            content + 2.0 * pad
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        response.widget_info(|| match self.selected {
            Some(on) => WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), on, self.label),
            None => WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), self.label),
        });
        if ui.is_rect_visible(rect) {
            let radius = CornerRadius::same(RADIUS);
            let fill = if response.is_pointer_button_down_on() {
                mix(fill, p.base, 0.25)
            } else if response.hovered() {
                match self.kind {
                    Kind::Primary => mix(fill, p.text, 0.12),
                    _ if on => fill,
                    _ => p.hover,
                }
            } else {
                fill
            };
            let painter = ui.painter();
            painter.rect(
                rect,
                radius,
                fill,
                Stroke::new(1.0, outline),
                StrokeKind::Inside,
            );
            let text = if response.hovered() && self.kind == Kind::Quiet && !on {
                p.text
            } else {
                text
            };
            let mut x = rect.center().x - content / 2.0;
            if let Some(icon) = self.icon {
                let at = Rect::from_center_size(
                    pos2(x + icon_size / 2.0, rect.center().y),
                    Vec2::splat(icon_size),
                );
                icons::paint(painter, at, icon, text);
                x += icon_space;
            }
            if let Some(galley) = galley {
                let y = rect.center().y - galley.size().y / 2.0;
                painter.galley_with_override_text_color(pos2(x, y), galley, text);
            }
            focus_ring(ui, &response, rect, f32::from(RADIUS));
        }
        if self.icon_only {
            response.on_hover_text(self.label)
        } else {
            response
        }
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t)
}

/// Outline shown around whatever the keyboard would activate.
pub fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.has_focus() {
        let stroke = Stroke::new(2.0, Palette::of(ui).focus);
        ui.painter()
            .rect_stroke(rect.expand(2.0), radius + 2.0, stroke, StrokeKind::Inside);
    }
}

/// An on/off switch with its label on the right.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let p = Palette::of(ui);
    let track = vec2(34.0, 18.0);
    let font = FontId::proportional(14.0);
    let room = ui.available_width().max(track.x + S2 + 40.0) - track.x - S2;
    let galley = one_line(ui, label, font, p.text, room);
    let size = vec2(track.x + S2 + galley.size().x, 26.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
        .widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, label));
    if ui.is_rect_visible(rect) {
        let track_rect =
            Rect::from_min_size(pos2(rect.left(), rect.center().y - track.y / 2.0), track);
        let (fill, knob, outline) = if *on {
            (p.accent_fill, p.on_accent, p.accent)
        } else {
            (p.field, p.muted, p.outline)
        };
        let painter = ui.painter();
        painter.rect(
            track_rect,
            9.0,
            fill,
            Stroke::new(1.0, outline),
            StrokeKind::Inside,
        );
        let x = if *on {
            track_rect.right() - 9.0
        } else {
            track_rect.left() + 9.0
        };
        let centre = pos2(x, track_rect.center().y);
        painter.circle_filled(centre, 6.0, knob);
        if *on {
            let tick = Rect::from_center_size(centre, Vec2::splat(8.0));
            icons::paint(painter, tick, Icon::Check, p.accent_fill);
        }
        let text_at = pos2(
            track_rect.right() + S2,
            rect.center().y - galley.size().y / 2.0,
        );
        painter.galley(text_at, galley, p.text);
        focus_ring(ui, &response, rect, f32::from(RADIUS));
    }
    response
}

// ---- small labels ---------------------------------------------------------

/// A pill with an icon and a word. The icon and word carry the meaning, not the colour.
pub fn chip(ui: &mut Ui, icon: Option<Icon>, text: &str, colour: Color32) -> Response {
    let p = Palette::of(ui);
    chip_filled(ui, icon, text, colour, p.raised)
}

pub fn chip_filled(
    ui: &mut Ui,
    icon: Option<Icon>,
    text: &str,
    colour: Color32,
    fill: Color32,
) -> Response {
    let icon_space = if icon.is_some() { 18.0 } else { 0.0 };
    let limit = ui.max_rect().width() - icon_space - 2.0 * S2;
    let galley = one_line(ui, text, FontId::proportional(12.5), colour, limit);
    let text_width = if text.is_empty() {
        -4.0
    } else {
        galley.size().x
    };
    let size = vec2(text_width + icon_space + 2.0 * S2, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, text));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 12.0, fill);
        if let Some(icon) = icon {
            let at = Rect::from_center_size(
                pos2(rect.left() + S2 + 7.0, rect.center().y),
                Vec2::splat(14.0),
            );
            icons::paint(painter, at, icon, colour);
        }
        let y = rect.center().y - galley.size().y / 2.0;
        painter.galley(pos2(rect.left() + S2 + icon_space, y), galley, colour);
    }
    response
}

/// Round tag with a person's initials in their colour.
pub fn person_tag(ui: &mut Ui, name: &str, colour: Color32, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let initials: String = name
        .split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .take(2)
        .collect();
    let painter = ui.painter();
    painter.circle_filled(rect.center(), size / 2.0, colour);
    if initials.is_empty() {
        icons::paint(
            painter,
            rect.shrink(size * 0.22),
            Icon::Person,
            Color32::BLACK,
        );
    } else {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            initials,
            theme::strong(size * 0.42),
            Color32::BLACK,
        );
    }
    response
}

#[must_use]
pub fn severity_look(p: &Palette, severity: Severity) -> (Icon, Color32) {
    match severity {
        Severity::Info => (Icon::Info, p.info),
        Severity::Warning => (Icon::Warning, p.warn),
        Severity::Problem => (Icon::Problem, p.bad),
    }
}

#[must_use]
pub fn health_look(p: &Palette, state: HealthState) -> (Icon, Color32, &'static str) {
    match state {
        HealthState::Ok => (Icon::CheckCircle, p.ok, "OK"),
        HealthState::Warning => (Icon::Warning, p.warn, "Needs attention"),
        HealthState::Failed => (Icon::Problem, p.bad, "Not working"),
        HealthState::Unknown => (Icon::Question, p.muted, "Not checked yet"),
    }
}

// ---- layout ---------------------------------------------------------------

/// A rounded panel that fills the available width.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let p = Palette::of(ui);
    card_with(ui, p.card, p.line, add)
}

pub fn card_with<R>(
    ui: &mut Ui,
    fill: Color32,
    outline: Color32,
    add: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, outline))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::splat(S2);
            // Grid columns are justified, which would stretch the words of long texts.
            ui.with_layout(Layout::top_down(Align::Min), add).inner
        })
}

pub fn card_heading(ui: &mut Ui, title: &str, hint: &str) {
    ui.add(Label::new(theme::card_title(title)).wrap());
    if !hint.is_empty() {
        ui.add_space(-S1);
        muted(ui, hint);
    }
    ui.add_space(S1);
}

/// Splits `count` items over as many equal columns as fit.
pub fn grid(ui: &mut Ui, min_width: f32, count: usize, mut add: impl FnMut(&mut Ui, usize)) {
    if count == 0 {
        return;
    }
    ui.spacing_mut().item_spacing = Vec2::splat(S3);
    let mut columns = 1usize;
    let mut needed = 2.0 * min_width + S3;
    while columns < count && needed <= ui.available_width() {
        columns += 1;
        needed += min_width + S3;
    }
    // Two even rows look better than one item alone on the last row.
    if columns > 2 && count % columns == 1 {
        columns -= 1;
    }
    let mut next = 0;
    while next < count {
        ui.columns(columns, |uis| {
            for ui in uis {
                if next < count {
                    ui.spacing_mut().item_spacing = Vec2::splat(S2);
                    add(ui, next);
                }
                next += 1;
            }
        });
    }
}

/// Content on the left, controls on the right; the left side is cut when space runs out.
pub fn sides(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    egui::Sides::new()
        .shrink_left()
        .spacing(S3)
        .show(ui, left, right);
}

/// Like [`sides`], for dense lists of names and values.
pub fn line(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    egui::Sides::new()
        .shrink_left()
        .spacing(S3)
        .height(20.0)
        .show(ui, left, right);
}

/// Buttons that wrap onto a second row in narrow windows.
pub fn row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_wrapped(add);
}

/// Message in the page with room for buttons below the text.
pub fn banner(ui: &mut Ui, severity: Severity, text: &str, actions: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui);
    let (kind, colour) = severity_look(&p, severity);
    card_with(ui, mix(p.card, colour, 0.08), colour, |ui| {
        ui.horizontal_top(|ui| {
            icon(ui, kind, 20.0, colour);
            ui.add_space(S1);
            ui.vertical(|ui| {
                ui.add(Label::new(text).wrap());
                actions(ui);
            });
        });
    });
}

/// What to show instead of an empty list.
pub fn empty(ui: &mut Ui, kind: Icon, title: &str, next_step: &str) {
    let colour = Palette::of(ui).muted;
    ui.vertical_centered(|ui| {
        ui.add_space(S4);
        icon(ui, kind, 28.0, colour);
        ui.add(Label::new(theme::bold(title)).wrap());
        muted(ui, next_step);
        ui.add_space(S4);
    });
}

/// Label, control, and an error or hint underneath.
pub fn field(
    ui: &mut Ui,
    label: &str,
    hint: &str,
    error: Option<&str>,
    add: impl FnOnce(&mut Ui) -> Response,
) {
    let p = Palette::of(ui);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = S1;
        let name = ui.add(Label::new(theme::small(label).color(p.text)));
        let _ = add(ui).labelled_by(name.id);
        if let Some(error) = error {
            ui.horizontal_top(|ui| {
                icon(ui, Icon::Problem, 14.0, p.bad);
                ui.add(Label::new(theme::small(error).color(p.bad)).wrap());
            });
        } else if !hint.is_empty() {
            muted_small(ui, hint);
        }
    });
}

/// Single-line text box in the program's style.
pub fn text_box(ui: &mut Ui, text: &mut String, hint: &str, max_chars: usize) -> Response {
    let p = Palette::of(ui);
    let hint = RichText::new(hint).color(p.muted);
    ui.add(
        TextEdit::singleline(text)
            .hint_text(hint)
            .char_limit(max_chars)
            .margin(Margin::symmetric(10, 7))
            .desired_width(f32::INFINITY),
    )
}

/// `12.4 MB` and similar.
#[must_use]
pub fn file_size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64;
    for unit in ["bytes", "KB", "MB"] {
        if value < 1024.0 {
            return if unit == "bytes" {
                format!("{bytes} bytes")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} GB")
}

/// `4 s ago`, `12 min ago` and similar.
#[must_use]
pub fn ago(now_ms: u64, then_ms: u64) -> String {
    let seconds = now_ms.saturating_sub(then_ms) / 1000;
    match seconds {
        0..=1 => "now".to_owned(),
        2..=59 => format!("{seconds} s ago"),
        60..=3_599 => format!("{} min ago", seconds / 60),
        3_600..=86_399 => format!("{} h ago", seconds / 3_600),
        86_400..=172_799 => "yesterday".to_owned(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_times_read_naturally() {
        assert_eq!(file_size(12), "12 bytes");
        assert_eq!(file_size(1_536), "1.5 KB");
        assert_eq!(file_size(18_612_224), "17.8 MB");
        assert_eq!(file_size(u64::MAX), "17179869184.0 GB");
        assert_eq!(ago(10_000, 9_500), "now");
        assert_eq!(ago(100_000, 58_000), "42 s ago");
        assert_eq!(ago(5, 9_000), "now");
        assert_eq!(ago(90_000_000, 0), "yesterday");
    }

    #[test]
    fn unsafe_text_is_defused() {
        assert_eq!(safe("a\u{202E}b\nc"), "abc");
        assert_eq!(safe(&"x".repeat(5_000)).chars().count(), MAX_SHOWN + 1);
    }
}
