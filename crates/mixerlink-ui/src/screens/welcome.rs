//! The first thing people see. The whole window is the logo tile: its two knobs meet, and
//! one button leads into the program. Then the tile shrinks to the navigation.

use crate::brand;
use crate::icons::Icon;
use crate::motion;
use crate::theme::{self, Palette};
use crate::widgets::Btn;
use egui::emath::easing::{cubic_in_out, cubic_out};
use egui::text::LayoutJob;
use egui::{
    Area, CentralPanel, Color32, Context, Frame, Id, Key, Label, LayerId, Modifiers, Order,
    Painter, Rect, RichText, Stroke, TextFormat, Ui, Vec2, lerp, pos2, vec2,
};

/// Seconds from the first picture to the finished page.
const OPENING: f32 = 1.3;
/// Seconds from the click to the program.
const LEAVING: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Welcome {
    Open,
    /// The program is already in use below, and the tile is on its way out.
    Leaving,
    #[default]
    Over,
}

/// Where things stand in a window of this size.
struct Place {
    rings: Rect,
    title: f32,
    gap: f32,
}

fn place(window: Rect) -> Place {
    let side = ((window.height() - 250.0) * 0.62)
        .min(window.width() * 0.5)
        .clamp(84.0, 300.0);
    let title = (side * 0.21).clamp(32.0, 60.0);
    let gap = (side * 0.12).clamp(12.0, 34.0);
    let below = gap + title * 1.2 + 26.0 + gap + 52.0;
    let top = window.center().y - (side + below) / 2.0;
    Place {
        rings: Rect::from_min_size(pos2(window.center().x - side / 2.0, top), Vec2::splat(side)),
        title,
        gap,
    }
}

fn words_layer() -> LayerId {
    LayerId::new(Order::Foreground, Id::unique("welcome-words"))
}

/// The part of the opening between two moments, from 0 to 1.
fn part(t: f32, from: f32, to: f32) -> f32 {
    ((t - from) / (to - from)).clamp(0.0, 1.0)
}

/// Returns true when the user wants to start.
pub fn show(ui: &mut Ui) -> bool {
    let p = Palette::of(ui);
    let window = ui.max_rect();
    let at = place(window);
    let t = motion::play(ui.ctx(), Id::unique("welcome-opening"), OPENING);

    // Drawn first, so that its button can answer with the knobs in the same frame.
    let mut start = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    let mut inviting = false;
    let rise = 16.0 * (1.0 - cubic_out(part(t, 0.5, 1.0)));
    let words = words_layer();
    Area::new(words.id)
        .order(words.order)
        .fixed_pos(pos2(window.left(), at.rings.bottom() + at.gap + rise))
        .fade_in(false)
        .show(ui.ctx(), |ui| {
            ui.set_width(window.width());
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.vertical_centered(|ui| {
                let shown = |ui: &mut Ui, from: f32, add: &mut dyn FnMut(&mut Ui)| {
                    ui.scope(|ui| {
                        ui.multiply_opacity(cubic_out(part(t, from, from + 0.3)));
                        add(ui);
                    });
                };
                shown(ui, 0.5, &mut |ui| {
                    ui.add(Label::new(name(&p, at.title)));
                });
                shown(ui, 0.6, &mut |ui| {
                    let text = "Work on the same FL Studio project together, live.";
                    let text = RichText::new(text).size(17.0).color(p.on_rail);
                    ui.add(Label::new(text).wrap());
                });
                ui.add_space(at.gap);
                shown(ui, 0.7, &mut |ui| {
                    let button = Btn::new("Let's make music").icon(Icon::Play);
                    let button = ui.add(button.primary().on_orange().hero());
                    start |= button.clicked();
                    inviting = button.hovered() || button.has_focus();
                });
            });
        });
    motion::leave_trace(ui.ctx(), words, true);

    CentralPanel::no_frame()
        .frame(Frame::new().fill(p.rail))
        .show(ui, |ui| {
            let painter = ui.painter();
            // The knobs come in turned up from both sides, and turn down while they link.
            let linked = cubic_in_out(part(t, 0.08, 0.6));
            let settled = cubic_out(part(t, 0.2, 0.95));
            let id = Id::unique("welcome-inviting");
            let lifted = motion::glide(ui.ctx(), id, if inviting { 0.3 } else { 0.0 }, 0.3);
            let turned = (1.0 - settled).max(lifted);
            let mut rings = brand::Rings::of_logo(&p);
            rings.apart = 2.0 * (1.0 - linked);
            rings.turned = [turned; 2];
            let mut faded = painter.clone();
            faded.multiply_opacity(cubic_out(part(t, 0.0, 0.2)));
            rings.paint(&faded, at.rings);
            wave(painter, at.rings, part(t, 0.52, 1.0));
        });
    start
}

/// A ring that runs outwards at the moment the two knobs link.
fn wave(painter: &Painter, rings: Rect, t: f32) {
    if t > 0.0 && t < 1.0 {
        let radius = rings.width() * lerp(0.5..=0.95, cubic_out(t));
        let colour = Color32::WHITE.gamma_multiply(0.45 * (1.0 - t));
        painter.circle_stroke(rings.center(), radius, Stroke::new(3.0 * (1.0 - t), colour));
    }
}

/// The name in the two colours of the rings.
fn name(p: &Palette, size: f32) -> LayoutJob {
    let rings = brand::Rings::of_logo(p);
    let mut job = LayoutJob::default();
    for (text, colour) in [("Mixer", rings.back), ("Link", rings.front)] {
        job.append(text, 0.0, TextFormat::simple(theme::strong(size), colour));
    }
    job
}

/// The words fade while the page leaves.
pub fn fade_words(ctx: &Context) {
    motion::leave_trace(ctx, words_layer(), false);
}

/// Draws the tile on its way to the navigation, which ends at `edge`. It is only a picture:
/// the program below can already be used. Returns true when it has arrived.
pub fn leave(ui: &Ui, window: Rect, edge: f32, logo: Option<Rect>) -> bool {
    let ctx = ui.ctx();
    let p = Palette::of(ui);
    let t = motion::play(ctx, Id::unique("welcome-leaving"), LEAVING);
    if t >= 1.0 {
        return true;
    }
    // First everything goes to its place, then the tabs show through.
    let gone = cubic_in_out(part(t, 0.0, 0.65));
    let layer = LayerId::new(Order::Middle, Id::unique("welcome-tile"));
    let mut painter = Painter::new(ctx.clone(), layer, window);
    painter.set_opacity(1.0 - part(t, 0.65, 1.0));
    let right = lerp(window.right()..=edge, gone);
    painter.rect_filled(window.with_max_x(right), 0.0, p.rail);
    if p.outlined() {
        painter.vline(right, window.y_range(), Stroke::new(1.0, p.line));
    }
    let from = place(window).rings;
    let to = logo.unwrap_or(from);
    let middle = from.center() + (to.center() - from.center()) * gone;
    let side = lerp(from.width()..=to.width(), gone);
    if logo.is_none() {
        painter.multiply_opacity(1.0 - gone);
    }
    brand::Rings::of_logo(&p).paint(&painter, Rect::from_center_size(middle, vec2(side, side)));
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_fits_into_every_window() {
        for [w, h] in [
            [2560.0, 1440.0],
            [1280.0, 800.0],
            [960.0, 640.0],
            [480.0, 320.0],
        ] {
            let at = place(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h)));
            let bottom = at.rings.bottom() + at.gap + at.title * 1.2 + 26.0 + at.gap + 52.0;
            assert!(at.rings.top() >= 8.0 && bottom <= h - 8.0, "{w} x {h}");
        }
    }
}
