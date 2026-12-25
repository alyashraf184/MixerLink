//! Building blocks shared by all screens.

use crate::brand;
use crate::icons::{self, Icon};
use crate::motion;
use crate::theme::{self, CARD_RADIUS, CONTROL_HEIGHT, Palette, RADIUS, S1, S2, S3, S4, mix};
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align, Align2, Color32, ComboBox, Context, CornerRadius, FontId, Frame, Galley, Id,
    InnerResponse, Label, LayerId, Layout, Margin, Modal, ModalResponse, Order, Popup, ProgressBar,
    Rect, Response, RichText, Sense, Stroke, StrokeKind, TextEdit, TextFormat, Ui, Vec2, Widget,
    WidgetInfo, pos2, vec2,
};
use mixerlink_app::api::HealthState;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::text::is_forbidden_char;
use std::f32::consts::{PI, TAU};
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
    let lit = motion::ease(
        ui.ctx(),
        response.id.with("lit"),
        response.hovered(),
        motion::QUICK,
    );
    ui.painter().extend(egui::Shape::dashed_line(
        &[pos2(r.left(), y), pos2(r.right(), y)],
        Stroke::new(1.0, colour.gamma_multiply(0.5 + 0.5 * lit)),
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

/// What the icon of a button does.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Rest,
    /// Turns once around when the button is pressed.
    SpinOnce,
    /// Keeps turning while something is being done.
    Busy,
    /// Stands at this angle, and turns there when it changes.
    Turned(f32),
    /// Becomes a check mark for a moment after a click.
    Confirm,
}

/// The only button type in the program.
#[derive(Debug, Clone)]
pub struct Btn<'a> {
    label: &'a str,
    icon: Option<Icon>,
    kind: Kind,
    act: Act,
    selected: Option<bool>,
    on_orange: bool,
    entry: bool,
    icon_only: bool,
    small: bool,
    large: bool,
    hero: bool,
}

impl<'a> Btn<'a> {
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            icon: None,
            kind: Kind::Normal,
            act: Act::Rest,
            selected: None,
            on_orange: false,
            entry: false,
            icon_only: false,
            small: false,
            large: false,
            hero: false,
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
    /// For buttons on an orange surface.
    #[must_use]
    pub const fn on_orange(mut self) -> Self {
        self.on_orange = true;
        self
    }
    /// A line of a [`menu`]: as wide as the menu, with the words on the left.
    #[must_use]
    pub const fn entry(mut self) -> Self {
        self.entry = true;
        self
    }
    /// The icon turns once when the button is pressed, for example "Check again".
    #[must_use]
    pub const fn spin_once(mut self) -> Self {
        self.act = Act::SpinOnce;
        self
    }
    /// The icon keeps turning, because the work goes on.
    #[must_use]
    pub const fn busy(mut self, busy: bool) -> Self {
        if busy {
            self.act = Act::Busy;
        }
        self
    }
    /// A chevron that points up while something is open.
    #[must_use]
    pub const fn chevron(mut self, open: bool) -> Self {
        self.icon = Some(Icon::ChevronDown);
        self.act = Act::Turned(if open { PI } else { 0.0 });
        self
    }
    /// Shows a check mark for a moment after a click, for example "Copy code".
    #[must_use]
    pub const fn confirms(mut self) -> Self {
        self.act = Act::Confirm;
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
    /// The one button of a page that is about nothing else.
    #[must_use]
    pub const fn hero(mut self) -> Self {
        self.hero = true;
        self
    }
    /// Turns the button into an on/off choice, for example a filter.
    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    fn look(&self, p: &Palette) -> Look {
        let clear = Color32::TRANSPARENT;
        let plain = |fill, hover, text| Look {
            fill,
            hover,
            text,
            hover_text: text,
            outline: Stroke::NONE,
        };
        let edge = Stroke::new(1.0, p.edge);
        if self.entry {
            let danger = self.kind == Kind::Danger;
            let text = if danger { p.bad } else { p.text };
            let hover = if danger {
                mix(p.hover, p.bad, 0.12)
            } else {
                p.hover
            };
            return plain(clear, hover, text);
        }
        match (self.kind, self.on_orange && !p.outlined()) {
            (Kind::Primary, true) => {
                plain(p.on_accent, mix(p.on_accent, Color32::WHITE, 0.16), p.text)
            }
            (_, true) => plain(
                mix(p.accent_fill, Color32::WHITE, 0.26),
                mix(p.accent_fill, Color32::WHITE, 0.42),
                p.on_accent,
            ),
            // Lighter, not darker: the dark letters need the contrast.
            (Kind::Primary, false) => plain(
                p.accent_fill,
                mix(p.accent_fill, Color32::WHITE, 0.2),
                p.on_accent,
            ),
            (Kind::Normal, false) => Look {
                outline: edge,
                ..plain(p.raised, p.hover, p.text)
            },
            // Between two shades, so it shows on cards and on messages.
            (Kind::Quiet, false) => Look {
                hover_text: p.text,
                ..plain(clear, mix(p.raised, p.hover, 0.5), p.muted)
            },
            (Kind::Danger, false) => Look {
                outline: Stroke::new(1.5, p.bad),
                ..plain(clear, mix(p.card, p.bad, 0.2), p.bad)
            },
        }
    }
}

struct Look {
    fill: Color32,
    hover: Color32,
    text: Color32,
    hover_text: Color32,
    outline: Stroke,
}

/// Where the parts of a button go.
struct Measured {
    height: f32,
    pad: f32,
    icon_size: f32,
    icon_space: f32,
    content: f32,
}

impl Widget for Btn<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = Palette::of(ui);
        let (height, pad, icon_size, font_size) = if self.hero {
            (52.0, 28.0, 18.0, 18.0)
        } else if self.small {
            (28.0, S3, 14.0, theme::SMALL)
        } else if self.large {
            (40.0, S4, 16.0, theme::BODY)
        } else {
            (CONTROL_HEIGHT, S4, 16.0, theme::BODY)
        };
        let icon_space = match self.icon {
            Some(_) if self.icon_only => icon_size,
            Some(_) => icon_size + 7.0,
            None => 0.0,
        };
        let galley = (!self.icon_only).then(|| {
            let font = if self.kind == Kind::Quiet || self.entry {
                FontId::proportional(font_size)
            } else {
                theme::strong(font_size)
            };
            let limit = ui.max_rect().width() - 2.0 * pad - icon_space;
            one_line(ui, self.label, font, p.text, limit)
        });
        let content = icon_space + galley.as_ref().map_or(0.0, |g| g.size().x);
        let width = if self.icon_only {
            height
        } else {
            content + 2.0 * pad
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        response.widget_info(|| match self.selected {
            Some(on) => WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), on, self.label),
            None => WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), self.label),
        });
        if response.clicked() {
            motion::fire(ui.ctx(), response.id);
        }
        if ui.is_rect_visible(rect) {
            let measured = Measured {
                height,
                pad,
                icon_size,
                icon_space,
                content,
            };
            self.draw(ui, &p, &response, &measured, galley);
        }
        if self.icon_only {
            response.on_hover_text(self.label)
        } else {
            response
        }
    }
}

impl Btn<'_> {
    fn draw(
        &self,
        ui: &Ui,
        p: &Palette,
        response: &Response,
        size: &Measured,
        galley: Option<Arc<Galley>>,
    ) {
        let ctx = ui.ctx();
        let id = response.id;
        let look = self.look(p);
        let follow = |name: &str, on: bool| motion::ease(ctx, id.with(name), on, motion::QUICK);
        let hovered = follow("hover", response.hovered());
        let pressed = follow("press", response.is_pointer_button_down_on());
        let chosen = follow("chosen", self.selected == Some(true));

        let mut fill = mix(look.fill, look.hover, hovered);
        let mut text = mix(look.text, look.hover_text, hovered);
        fill = mix(fill, mix(p.chosen, p.on_chosen, 0.12 * hovered), chosen);
        text = mix(text, p.on_chosen, chosen);
        let mut outline = look.outline;
        outline.color = outline.color.gamma_multiply(1.0 - chosen);
        let off = follow("off", !ui.is_enabled());
        if off > 0.0 {
            // Blended instead of see-through, so overlapping strokes do not show.
            let ground = if self.on_orange {
                p.accent_fill
            } else {
                p.card
            };
            if fill.a() > 0 {
                fill = mix(fill, ground, 0.6 * off);
            }
            text = mix(text, ground, 0.5 * off);
            outline.color = mix(outline.color, ground, 0.5 * off);
        }

        let painter = ui.painter();
        // A pressed button gives way a little.
        let rect = response.rect.shrink(1.5 * pressed);
        let radius = if self.entry {
            f32::from(RADIUS) - 1.0
        } else {
            rect.height() / 2.0
        };
        painter.rect(rect, radius, fill, outline, StrokeKind::Inside);
        if let Some(t) = motion::fading(ctx, id, 0.35).filter(|_| !self.entry) {
            // A ring that leaves the button, so every click is answered.
            let grow = 1.0 + 5.0 * t;
            let ring = if self.on_orange {
                p.on_accent
            } else {
                p.accent
            };
            painter.rect_stroke(
                rect.expand(grow),
                radius + grow,
                Stroke::new(2.0 * (1.0 - t), ring.gamma_multiply(1.0 - t)),
                StrokeKind::Middle,
            );
        }

        let mut x = rect.center().x - size.content / 2.0;
        let start = rect.left() + size.pad - 1.5 * pressed;
        if self.entry {
            x = start - S1;
        } else if !self.icon_only {
            x = x.max(start);
        }
        if let Some(icon) = self.icon {
            let middle = pos2(x + size.icon_size / 2.0, rect.center().y);
            let at = Rect::from_center_size(middle, Vec2::splat(size.icon_size));
            self.draw_icon(ui, id, at, icon, text);
            x += size.icon_space;
        }
        if let Some(galley) = galley {
            let y = rect.center().y - galley.size().y / 2.0;
            painter.galley_with_override_text_color(pos2(x, y), galley, text);
        }
        let round = if self.entry {
            radius
        } else {
            size.height / 2.0
        };
        focus_ring(ui, response, response.rect, round);
    }

    fn draw_icon(&self, ui: &Ui, id: Id, at: Rect, icon: Icon, colour: Color32) {
        let (ctx, painter) = (ui.ctx(), ui.painter());
        match self.act {
            Act::Rest => icons::paint(painter, at, icon, colour),
            Act::SpinOnce => {
                let turn = motion::fading(ctx, id, 0.5).unwrap_or(0.0) * TAU;
                icons::paint_turned(painter, at, icon, colour, turn);
            }
            Act::Busy => {
                let mut turn = 0.0;
                if motion::enabled(ctx) {
                    #[allow(clippy::cast_possible_truncation)]
                    let part = ui.input(|i| i.time).fract() as f32;
                    turn = part * TAU;
                    ctx.request_repaint_after(std::time::Duration::from_millis(33));
                }
                icons::paint_turned(painter, at, icon, colour, turn);
            }
            Act::Turned(angle) => {
                let turn = motion::glide(ctx, id.with("turn"), angle, motion::MOVE);
                icons::paint_turned(painter, at, icon, colour, turn);
            }
            Act::Confirm if motion::recent(ctx, id, 1.4) => {
                let part = motion::fading(ctx, id, 0.25).unwrap_or(1.0);
                icons::paint_check(painter, at, colour, part);
            }
            Act::Confirm => icons::paint(painter, at, icon, colour),
        }
    }
}

/// Outline shown around whatever the keyboard would activate.
pub fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    let id = response.id.with("focus");
    let t = motion::ease(ui.ctx(), id, response.has_focus(), motion::QUICK);
    if t > 0.0 {
        let gap = 1.0 + 2.0 * t;
        let colour = Palette::of(ui).focus.gamma_multiply(t);
        ui.painter().rect_stroke(
            rect.expand(gap),
            radius + gap,
            Stroke::new(2.0, colour),
            StrokeKind::Middle,
        );
    }
}

/// An on/off switch with its label on the right.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let p = Palette::of(ui);
    let track = vec2(40.0, 22.0);
    let gap = 10.0;
    let font = FontId::proportional(theme::BODY);
    let room = ui.available_width().max(track.x + gap + 40.0) - track.x - gap;
    let galley = one_line(ui, label, font, p.text, room);
    let size = vec2(track.x + gap + galley.size().x, 28.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
        .widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, label));
    if ui.is_rect_visible(rect) {
        let ctx = ui.ctx();
        let t = motion::ease(ctx, response.id.with("on"), *on, motion::MOVE);
        let lit = motion::ease(
            ctx,
            response.id.with("hover"),
            response.hovered(),
            motion::QUICK,
        );
        let track_rect =
            Rect::from_min_size(pos2(rect.left(), rect.center().y - track.y / 2.0), track);
        let painter = ui.painter();
        painter.rect(
            track_rect,
            track.y / 2.0,
            mix(mix(p.field, p.raised, lit), p.accent_fill, t),
            Stroke::new(1.5, mix(mix(p.outline, p.muted, lit), p.accent_fill, t)),
            StrokeKind::Inside,
        );
        // A small knob: its pointer turns from "off" at the left to "on" at the right.
        let radius = 7.0;
        let from = track_rect.left() + 11.0;
        let to = track_rect.right() - 11.0;
        let centre = pos2(from + (to - from) * t, track_rect.center().y);
        painter.circle_filled(centre, radius, mix(p.muted, p.on_accent, t));
        let angle = -0.75 * PI + 0.5 * PI * t;
        let pointer = vec2(angle.cos(), angle.sin());
        brand::round_line(
            painter,
            centre + pointer * 1.5,
            centre + pointer * 4.0,
            Stroke::new(2.2, mix(p.field, p.accent_fill, t)),
        );
        let text_at = pos2(
            track_rect.right() + gap,
            rect.center().y - galley.size().y / 2.0,
        );
        painter.galley(text_at, galley, p.text);
        focus_ring(ui, &response, track_rect, track.y / 2.0);
    }
    response
}

/// Two or more choices of which one is on, in one track. Returns the clicked one.
pub fn segments(ui: &mut Ui, id_salt: &str, labels: &[&str], current: usize) -> Option<usize> {
    let p = Palette::of(ui);
    let height = CONTROL_HEIGHT;
    let font = theme::strong(theme::BODY);
    let limit = ui.available_width();
    let galleys: Vec<_> = labels
        .iter()
        .map(|label| one_line(ui, label, font.clone(), p.text, limit))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 2.0 * S4).collect();
    let total = widths.iter().sum::<f32>().min(limit);
    let (track, _) = ui.allocate_exact_size(vec2(total, height), Sense::hover());
    let id = ui.scope_id().with(id_salt);
    let painter = ui.painter().clone();
    painter.rect(
        track,
        height / 2.0,
        p.field,
        Stroke::new(1.0, p.edge),
        StrokeKind::Inside,
    );
    let part = |index: usize| {
        let left = track.left() + widths.iter().take(index).sum::<f32>();
        let width = widths.get(index).copied().unwrap_or_default();
        Rect::from_min_size(pos2(left, track.top()), vec2(width, height))
    };
    let ctx = ui.ctx();
    let chosen = part(current);
    let x = motion::glide(
        ctx,
        id.with("x"),
        chosen.left() - track.left(),
        motion::MOVE,
    );
    let w = motion::glide(ctx, id.with("w"), chosen.width(), motion::MOVE);
    let thumb = Rect::from_min_size(pos2(track.left() + x, track.top()), vec2(w, height));
    let thumb = thumb.shrink(3.0);

    let mut clicked = None;
    let mut parts = Vec::new();
    for (index, (galley, label)) in galleys.into_iter().zip(labels).enumerate() {
        let rect = part(index);
        let response = ui.interact(rect, id.with(index), Sense::click());
        let on = index == current;
        response
            .widget_info(|| WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), on, *label));
        if response.clicked() {
            clicked = Some(index);
        }
        let hover = response.id.with("hover");
        let lit = motion::ease(ui.ctx(), hover, response.hovered(), motion::QUICK);
        let at = rect.center() - galley.size() / 2.0;
        let colour = mix(p.muted, p.text, lit);
        painter.galley_with_override_text_color(at, Arc::clone(&galley), colour);
        parts.push((at, galley, response));
    }
    painter.rect_filled(thumb, thumb.height() / 2.0, p.chosen);
    // The words once more in the dark colour, but only where the bright part covers them.
    let covered = painter.with_clip_rect(thumb.intersect(painter.clip_rect()));
    for (at, galley, response) in parts {
        covered.galley_with_override_text_color(at, galley, p.on_chosen);
        focus_ring(ui, &response, response.rect.shrink(3.0), height / 2.0 - 3.0);
    }
    clicked
}

// ---- menus and dialogs ----------------------------------------------------

/// Room for the finger and the eye in menu entries, and a bright one for the chosen one.
fn menu_style(ui: &mut Ui) {
    let p = Palette::of(ui);
    ui.spacing_mut().button_padding = vec2(10.0, 7.0);
    ui.spacing_mut().item_spacing.y = 2.0;
    let visuals = ui.visuals_mut();
    visuals.selection.bg_fill = p.chosen;
    visuals.selection.stroke = Stroke::new(1.0, p.on_chosen);
    if !p.outlined() {
        visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        visuals.widgets.hovered.bg_stroke = Stroke::NONE;
        visuals.widgets.active.bg_stroke = Stroke::NONE;
    }
}

/// A menu that opens under `button`.
pub fn menu(button: &Response, add: impl FnOnce(&mut Ui)) {
    let popup = Popup::menu(button);
    let id = popup.get_id();
    popup.gap(6.0).show(|ui| {
        menu_style(ui);
        add(ui);
    });
    let open = Popup::is_id_open(&button.ctx, id);
    motion::leave_trace(&button.ctx, LayerId::new(Order::Foreground, id), open);
}

/// One of several values, picked from a list.
pub fn dropdown(
    ui: &mut Ui,
    id_salt: &str,
    width: f32,
    selected: &str,
    add: impl FnOnce(&mut Ui),
) -> Response {
    let chevron = ui.scope_id().with((id_salt, "chevron"));
    let response = ComboBox::from_id_salt(id_salt)
        .selected_text(selected)
        .width(width)
        .truncate()
        .icon(move |ui, rect, _, open| {
            let p = Palette::of(ui);
            let turn = motion::ease(ui.ctx(), chevron, open, motion::MOVE) * PI;
            let colour = mix(p.muted, p.accent, turn / PI);
            let at = Rect::from_center_size(rect.center(), Vec2::splat(14.0));
            icons::paint_turned(ui.painter(), at, Icon::ChevronDown, colour, turn);
        })
        .show_ui(ui, |ui| {
            menu_style(ui);
            add(ui);
        })
        .response;
    let layer = LayerId::new(Order::Foreground, response.id.with("popup"));
    motion::leave_trace(ui.ctx(), layer, ComboBox::is_open(ui.ctx(), response.id));
    response
}

/// A dialog in the middle of the window. It rises into place; see [`dialog_closed`].
pub fn dialog<R>(
    ctx: &Context,
    id: Id,
    width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> ModalResponse<R> {
    let rise = motion::appear(ctx, id.with("rise"), motion::MOVE);
    let area =
        Modal::default_area(id).anchor(Align2::CENTER_CENTER, vec2(0.0, 14.0 * (1.0 - rise)));
    let style = ctx.global_style();
    // Like a card, so everything on it looks as it does on the pages.
    let frame = Frame::window(&style).fill(Palette::of_ctx(ctx).card);
    let response = Modal::new(id)
        .area(area)
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_width(width.min(ctx.content_rect().width() - 80.0));
            add(ui)
        });
    motion::leave_trace(ctx, LayerId::new(Order::Foreground, id), true);
    response
}

/// To be called instead of [`dialog`] while it is closed, so it can fade out.
pub fn dialog_closed(ctx: &Context, id: Id) {
    motion::leave_trace(ctx, LayerId::new(Order::Foreground, id), false);
}

// ---- small labels ---------------------------------------------------------

/// An icon and a word. Both carry the meaning, not only the colour.
pub fn chip(ui: &mut Ui, icon: Option<Icon>, text: &str, colour: Color32) -> Response {
    let gap = if text.is_empty() { 0.0 } else { 6.0 };
    let icon_space = if icon.is_some() { 15.0 + gap } else { 0.0 };
    let limit = ui.max_rect().width() - icon_space;
    let galley = one_line(ui, text, FontId::proportional(theme::SMALL), colour, limit);
    let size = vec2(icon_space + galley.size().x, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, text));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if let Some(icon) = icon {
            let at =
                Rect::from_center_size(pos2(rect.left() + 7.5, rect.center().y), Vec2::splat(15.0));
            icons::paint(painter, at, icon, colour);
        }
        let y = rect.center().y - galley.size().y / 2.0;
        painter.galley(pos2(rect.left() + icon_space, y), galley, colour);
    }
    response
}

/// A short word on a filled tag, for the rare thing that must not be overlooked.
pub fn tag(ui: &mut Ui, text: &str, colour: Color32, fill: Color32) -> Response {
    let galley = one_line(ui, text, theme::strong(12.0), colour, 200.0);
    let size = vec2(galley.size().x + 2.0 * S2, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, text));
    ui.painter().rect_filled(rect, 6.0, fill);
    let at = rect.center() - galley.size() / 2.0;
    ui.painter().galley(at, galley, colour);
    response
}

/// An icon inside a ring, like a knob of the logo.
pub fn ringed(ui: &mut Ui, kind: Icon, size: f32, ring: Color32, colour: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let width = (size * 0.095).max(2.5);
    let painter = ui.painter();
    painter.circle_stroke(
        rect.center(),
        (size - width) / 2.0,
        Stroke::new(width, ring),
    );
    icons::paint(painter, rect.shrink(size * 0.29), kind, colour);
    response
}

/// A ring in a person's colour with their initials.
pub fn person_tag(ui: &mut Ui, name: &str, colour: Color32, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = Palette::of(ui);
    let initials: String = name
        .split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .take(2)
        .collect();
    let painter = ui.painter();
    let width = (size * 0.09).max(2.0);
    painter.circle(
        rect.center(),
        (size - width) / 2.0,
        mix(p.card, colour, 0.14),
        Stroke::new(width, colour),
    );
    if initials.is_empty() {
        icons::paint(painter, rect.shrink(size * 0.27), Icon::Person, p.text);
    } else {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            initials,
            theme::strong(size * 0.36),
            p.text,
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

/// How good it is that everybody has this many percent of something.
#[must_use]
pub const fn share_colour(p: &Palette, percent: u8) -> Color32 {
    match percent {
        95.. => p.ok,
        70..=94 => p.accent,
        _ => p.warn,
    }
}

// ---- layout ---------------------------------------------------------------

/// A flat tile that fills the available width.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
    let p = Palette::of(ui);
    card_with(ui, p.card, p.edge, add)
}

pub fn card_with<R>(
    ui: &mut Ui,
    fill: Color32,
    outline: Color32,
    add: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    let margin = card_margin(ui);
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, outline))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::same(margin))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::splat(S2);
            // Grid columns are justified, which would stretch the words of long texts.
            ui.with_layout(Layout::top_down(Align::Min), add).inner
        })
}

fn card_margin(ui: &Ui) -> i8 {
    if ui.available_width() < 420.0 { 14 } else { 20 }
}

/// A card that reaches down to `bottom`, or further when its content needs it. `add` learns
/// where its space ends, and returns how much of its height only served to fill it. Returns
/// where the card would end without that.
pub fn card_down_to(
    ui: &mut Ui,
    bottom: f32,
    fill: Color32,
    add: impl FnOnce(&mut Ui, f32) -> f32,
) -> f32 {
    // The outline takes one point, also where it is invisible.
    let border = f32::from(card_margin(ui)) + 1.0;
    let outline = Palette::of(ui).edge;
    card_with(ui, fill, outline, |ui| {
        let end = bottom - border;
        ui.set_min_height((end - ui.cursor().top()).max(0.0));
        let content = ui.scope(|ui| add(ui, end));
        content.response.rect.bottom() - content.inner + border
    })
    .inner
}

/// Like [`grid`], for columns of one or more cards that all end on the same line. `add` draws
/// a column down to the given line and returns where it would end by itself.
pub fn level(
    ui: &mut Ui,
    id_salt: &str,
    min_width: f32,
    count: usize,
    mut add: impl FnMut(&mut Ui, usize, f32) -> f32,
) {
    let id = ui.scope_id().with(("level", id_salt));
    let one_row = columns_for(ui, min_width, count) >= count;
    // The tallest column of the last frame.
    let target = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let mut tallest = 0.0_f32;
    grid(ui, min_width, count, |ui, index| {
        ui.spacing_mut().item_spacing.y = S3;
        let top = ui.cursor().top();
        let bottom = if one_row { top + target } else { top };
        tallest = tallest.max(add(ui, index, bottom) - top);
    });
    if one_row && (tallest - target).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, tallest));
        ui.ctx().request_repaint();
    }
}

pub fn card_heading(ui: &mut Ui, title: &str, hint: &str) {
    ui.add(Label::new(theme::card_title(title)).wrap());
    if !hint.is_empty() {
        ui.add_space(-S1);
        muted(ui, hint);
    }
    ui.add_space(S1);
}

/// A heading with a quiet button at the right end.
pub fn card_heading_with(ui: &mut Ui, title: &str, button: Btn<'_>) -> Response {
    let height = 24.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let mut right = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((title, "button"))
            // The button is a little taller than the row.
            .max_rect(rect.expand2(vec2(0.0, 2.0)).with_max_x(rect.right() + S3))
            .layout(Layout::right_to_left(Align::Center)),
    );
    let response = right.add(button.quiet().small());
    let mut left = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.with_max_x(response.rect.left() - S2))
            .layout(Layout::top_down(Align::Min)),
    );
    cut(&mut left, theme::card_title(title));
    ui.add_space(S1);
    response
}

/// A small quiet button whose word lines up with the text above it. The invisible edge of
/// the button hangs out to the left.
pub fn hanging(ui: &mut Ui, button: Btn<'_>) -> Response {
    let size = vec2(ui.available_width(), 28.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((button.label, "hanging"))
            .max_rect(rect.with_min_x(rect.left() - S3))
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.add(button.quiet().small())
}

/// The same at the right end of a line: the word lines up with the right edge of the texts.
/// For the right side of [`sides`] and [`line`].
pub fn hanging_right(ui: &mut Ui, button: Btn<'_>) -> Response {
    let space = ui.available_rect_before_wrap();
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((button.label, "hanging"))
            .max_rect(space.with_max_x(space.right() + S3))
            .layout(Layout::right_to_left(Align::Center)),
    );
    let response = child.add(button.quiet().small());
    ui.advance_cursor_after_rect(response.rect.with_max_x(space.right()));
    response
}

/// How many columns of at least `min_width` fit.
fn columns_for(ui: &Ui, min_width: f32, count: usize) -> usize {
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
    columns
}

/// Splits `count` items over as many equal columns as fit.
pub fn grid(ui: &mut Ui, min_width: f32, count: usize, mut add: impl FnMut(&mut Ui, usize)) {
    if count == 0 {
        return;
    }
    ui.spacing_mut().item_spacing = Vec2::splat(S3);
    let columns = columns_for(ui, min_width, count);
    let mut next = 0;
    while next < count {
        ui.columns(columns, |uis| {
            for ui in uis {
                if next < count {
                    // Neighbours need their own ids, or their animations get mixed up.
                    ui.push_id(next, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::splat(S2);
                        add(ui, next);
                    });
                }
                next += 1;
            }
        });
    }
}

/// Like [`grid`], but every item is a card, and cards next to each other are equally tall.
pub fn card_grid(
    ui: &mut Ui,
    id_salt: &str,
    min_width: f32,
    count: usize,
    mut add: impl FnMut(&mut Ui, usize),
) {
    let id = ui.scope_id().with(("card-grid", id_salt));
    let one_row = columns_for(ui, min_width, count) >= count;
    // The tallest content of the last frame.
    let target = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let mut tallest = 0.0_f32;
    grid(ui, min_width, count, |ui, index| {
        card(ui, |ui| {
            if one_row {
                ui.set_min_height(target);
            }
            let content = ui.scope(|ui| add(ui, index)).response.rect.height();
            tallest = tallest.max(content);
        });
    });
    if one_row && (tallest - target).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, tallest));
        ui.ctx().request_repaint();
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

/// Many small choices that wrap onto as many rows as needed.
pub fn choices(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 28.0;
        ui.spacing_mut().item_spacing = Vec2::splat(6.0);
        ui.horizontal_wrapped(add);
    });
}

/// Message in the page with room for buttons below the text.
pub fn banner(ui: &mut Ui, severity: Severity, text: &str, actions: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui);
    let (kind, colour) = severity_look(&p, severity);
    let outline = if p.outlined() { colour } else { p.edge };
    card_with(ui, mix(p.card, colour, 0.14), outline, |ui| {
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
    let p = Palette::of(ui);
    ui.vertical_centered(|ui| {
        ui.add_space(S4);
        ringed(ui, kind, 52.0, brand::quiet_track(&p), p.muted);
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
    // More space outside than inside, so it is clear which label belongs to which field.
    ui.add_space(S1);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        let name = ui.add(Label::new(theme::small(label).color(p.text)));
        let control = add(ui).labelled_by(name.id);
        if let Some(error) = error {
            let seen = motion::appear(ui.ctx(), control.id.with("error"), motion::MOVE);
            ui.horizontal_top(|ui| {
                ui.multiply_opacity(seen);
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
    text_box_with(ui, text, hint, max_chars, Margin::symmetric(12, 8))
}

/// A text box with a magnifying glass.
pub fn search_box(ui: &mut Ui, text: &mut String, hint: &str, max_chars: usize) -> Response {
    let margin = Margin {
        left: 34,
        ..Margin::symmetric(12, 8)
    };
    let response = text_box_with(ui, text, hint, max_chars, margin);
    let p = Palette::of(ui);
    let id = response.id.with("glass");
    let t = motion::ease(ui.ctx(), id, response.has_focus(), motion::MOVE);
    let at = pos2(response.rect.left() + 19.0, response.rect.center().y);
    let at = Rect::from_center_size(at, Vec2::splat(15.0));
    icons::paint(ui.painter(), at, Icon::Search, mix(p.muted, p.accent, t));
    response
}

fn text_box_with(
    ui: &mut Ui,
    text: &mut String,
    hint: &str,
    max_chars: usize,
    margin: Margin,
) -> Response {
    let p = Palette::of(ui);
    let hint = RichText::new(hint).color(p.muted);
    let response = ui.add(
        TextEdit::singleline(text)
            .hint_text(hint)
            .char_limit(max_chars)
            .margin(margin)
            .desired_width(f32::INFINITY),
    );
    // The outline itself comes from egui; this halo grows around it.
    let id = response.id.with("halo");
    let t = motion::ease(ui.ctx(), id, response.has_focus(), motion::MOVE);
    if t > 0.0 {
        let grow = 2.5 * t;
        ui.painter().rect_stroke(
            response.rect.expand(grow),
            f32::from(RADIUS) + grow,
            Stroke::new(3.0, p.accent.gamma_multiply(0.28 * t)),
            StrokeKind::Middle,
        );
    }
    response
}

/// A text box for a number, no wider than it needs to be.
pub fn number_box(ui: &mut Ui, text: &mut String, hint: &str, max_chars: usize) -> Response {
    let width = 150.0_f32.min(ui.available_width());
    ui.allocate_ui(vec2(width, CONTROL_HEIGHT), |ui| {
        text_box(ui, text, hint, max_chars)
    })
    .inner
}

/// How much of a transfer is done. The bar flows from step to step.
pub fn progress_bar(ui: &mut Ui, id: Id, part: f32, width: f32) {
    let p = Palette::of(ui);
    let part = motion::glide(ui.ctx(), id, part, 0.3);
    ui.scope(|ui| {
        ui.visuals_mut().extreme_bg_color = brand::quiet_track(&p);
        ui.add(
            ProgressBar::new(part)
                .desired_width(width)
                .desired_height(8.0)
                .fill(p.accent_fill),
        );
    });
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
