//! The shapes of the logo as drawing code: two linked rings, and the mixer knob that each
//! of them stands for. `assets/logo.svg` uses the same numbers.

use crate::theme::{self, Palette};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Ui, Vec2, lerp, pos2, vec2};
use std::f32::consts::{PI, TAU};

/// The rings fill this square of the 256 x 256 logo.
const LOGO_FROM: f32 = 36.0;
const LOGO_SIDE: f32 = 184.0;
const STEPS: u8 = 180;

/// A line with round ends, like the pointers of the knobs. It is one filled shape: a line
/// with two circles on top would show the circles as thicker spots.
pub fn round_line(painter: &Painter, from: Pos2, to: Pos2, stroke: Stroke) {
    const STEPS: u8 = 8;
    let radius = stroke.width / 2.0;
    let angle = if from == to { 0.0 } else { (to - from).angle() };
    let end = |centre: Pos2, first: f32| {
        (0..=STEPS).map(move |i| {
            let along = f32::from(i) / f32::from(STEPS) * PI;
            centre + direction(first + along) * radius
        })
    };
    let outline: Vec<Pos2> = end(from, angle + PI / 2.0)
        .chain(end(to, angle - PI / 2.0))
        .collect();
    painter.add(Shape::convex_polygon(outline, stroke.color, Stroke::NONE));
}

/// The round end of a curve.
pub fn round_end(painter: &Painter, at: Pos2, stroke: Stroke) {
    round_line(painter, at, at, stroke);
}

fn direction(angle: f32) -> Vec2 {
    let (sin, cos) = angle.sin_cos();
    vec2(cos, sin)
}

/// How the two rings stand.
#[derive(Debug, Clone, Copy)]
pub struct Rings {
    pub back: Color32,
    pub front: Color32,
    /// 0 = linked as in the logo, 1 = side by side without touching, more = further away.
    pub apart: f32,
    /// How far each knob is turned up, 0 to 1. At 0 the pointers stand as in the logo.
    pub turned: [f32; 2],
}

/// Real knobs have stops. Between these the pointers never reach the other ring.
const FULL_TURN: f32 = 1.2 * PI;

impl Rings {
    /// The logo itself, on the navigation and on the welcome page.
    #[must_use]
    pub fn of_logo(p: &Palette) -> Self {
        let back = if p.outlined() { p.accent } else { p.on_rail };
        Self::linked(back, Color32::WHITE)
    }

    /// As in the logo.
    #[must_use]
    pub const fn linked(back: Color32, front: Color32) -> Self {
        Self {
            back,
            front,
            apart: 0.0,
            turned: [0.0; 2],
        }
    }

    pub fn paint(&self, painter: &Painter, rect: Rect) {
        let scale = rect.width().min(rect.height()) / LOGO_SIDE;
        let origin = rect.center() - Vec2::splat(scale * LOGO_SIDE / 2.0);
        let place = |p: Vec2| origin + (p - Vec2::splat(LOGO_FROM)) * scale;
        let apart = self.apart.clamp(0.0, 1.0);
        let radius = lerp(54.0..=38.0, apart);
        let away = (self.apart - 1.0).max(0.0);
        let shift = lerp(28.28..=40.0, apart) + 60.0 * away;
        let middle = Vec2::splat(128.0);
        let centres = [middle + vec2(-shift, shift), middle + vec2(shift, -shift)];
        let width = lerp(18.0..=15.0, apart);
        for (index, colour) in [self.back, self.front].into_iter().enumerate() {
            let (own, other) = (centres[index], centres[1 - index]);
            let stroke = Stroke::new(width * scale, colour);
            // Each ring passes under the other one once: the first one at the upper left
            // crossing, the second one at the lower right.
            let hidden = |p: Vec2| {
                let near = ((p - other).length() - radius).abs() < width / 2.0 + 7.0;
                let upper_left = p.x + p.y < 256.0;
                near && upper_left == (index == 0)
            };
            let point = |step: u8| {
                own + direction(f32::from(step % STEPS) / f32::from(STEPS) * TAU) * radius
            };
            match (0..STEPS).find(|step| hidden(point(*step))) {
                None => {
                    painter.circle_stroke(place(own), radius * scale, stroke);
                }
                Some(gap) => {
                    // Start inside the gap, so the visible part is one piece.
                    let visible: Vec<Pos2> = (0..STEPS)
                        .map(|step| point(((u16::from(step) + u16::from(gap)) % 180) as u8))
                        .filter(|p| !hidden(*p))
                        .map(place)
                        .collect();
                    painter.add(Shape::line(visible, stroke));
                }
            }
            // The other ring is on opposite sides of the two, so they turn opposite ways.
            let way = if index == 0 { -FULL_TURN } else { FULL_TURN };
            let pointer = direction(-0.75 * PI + self.turned[index] * way);
            let reach = radius / 54.0;
            round_line(
                painter,
                place(own + pointer * 12.0 * reach),
                place(own + pointer * 27.0 * reach),
                Stroke::new(16.0 * reach * scale, colour),
            );
        }
    }
}

/// A mixer knob turned to `value` (0 to 1), from seven o'clock to five o'clock.
pub fn knob(painter: &Painter, rect: Rect, value: f32, colour: Color32, track: Color32) {
    const FROM: f32 = 0.75 * PI;
    const SWEEP: f32 = 1.5 * PI;
    let side = rect.width().min(rect.height());
    let width = side * 0.105;
    let radius = side / 2.0 - width / 2.0;
    let centre = rect.center();
    let arc = |to: f32, colour: Color32| {
        let stroke = Stroke::new(width, colour);
        let points: Vec<Pos2> = (0..=48u8)
            .map(|i| centre + direction(FROM + SWEEP * to * f32::from(i) / 48.0) * radius)
            .collect();
        for end in [points.first(), points.last()].into_iter().flatten() {
            round_end(painter, *end, stroke);
        }
        painter.add(Shape::line(points, stroke));
    };
    let value = value.clamp(0.0, 1.0);
    arc(1.0, track);
    if value > 0.0 {
        arc(value, colour);
    }
    let pointer = direction(FROM + SWEEP * value);
    round_line(
        painter,
        centre + pointer * radius * 0.28,
        centre + pointer * radius * 0.6,
        Stroke::new(width, colour),
    );
}

/// The rings at work: somebody turns both knobs up and down while MixerLink waits.
pub fn waiting(ui: &mut Ui, size: f32, apart: f32) {
    const SECONDS: f64 = 2.4;
    let p = Palette::of(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let moving = crate::motion::enabled(ui.ctx());
    let mut turned = [0.0; 2];
    if moving {
        #[allow(clippy::cast_possible_truncation)]
        let part = (ui.input(|i| i.time) / SECONDS).fract() as f32;
        let at = |part: f32| 0.5 - 0.5 * (part * TAU).cos();
        turned = [at(part), at(part + 0.12)];
    }
    let rings = Rings {
        apart,
        turned,
        ..Rings::linked(p.accent, p.text)
    };
    rings.paint(ui.painter(), rect);
    if moving && ui.is_rect_visible(rect) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(33));
    }
}

/// Fills the notch between a straight edge and a round corner of `radius` with `outside`.
/// `corner` is the tip, and `inward` points from it towards the round surface.
pub fn notch(painter: &Painter, corner: Pos2, inward: Vec2, radius: f32, colours: [Color32; 2]) {
    let [outside, inside] = colours;
    let centre = pos2(corner.x + inward.x * radius, corner.y + inward.y * radius);
    let square = Rect::from_two_pos(corner, centre);
    let painter = painter.with_clip_rect(square.intersect(painter.clip_rect()));
    painter.rect_filled(square, 0.0, outside);
    painter.circle_filled(centre, radius, inside);
}

/// The tint for lines and tracks that sit on `surface` without standing out.
#[must_use]
pub fn quiet_track(p: &Palette) -> Color32 {
    if p.outlined() {
        p.line
    } else {
        theme::mix(p.raised, p.muted, 0.12)
    }
}
