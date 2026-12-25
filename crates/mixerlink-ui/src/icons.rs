//! Line icons drawn with code, so they stay sharp at every size and need no font.
//! Coordinates are on a 24 x 24 grid. Lines end round, like the pointers in the logo.

use crate::brand;
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, emath::Rot2};
use std::f32::consts::{PI, TAU};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Home,
    Compare,
    Faders,
    Folder,
    Plug,
    Gear,
    Pause,
    Play,
    Lock,
    Shield,
    ShieldOff,
    Check,
    CheckCircle,
    Cross,
    Warning,
    Problem,
    Info,
    Question,
    Copy,
    Search,
    Refresh,
    Download,
    Upload,
    Trash,
    Undo,
    Person,
    People,
    Eye,
    ChevronDown,
    ChevronUp,
    Plus,
    Leave,
    Project,
    Sample,
    Send,
    Blocked,
    Clock,
    Swap,
    Activity,
    Note,
    More,
}

struct Pen<'a> {
    painter: &'a Painter,
    centre: Pos2,
    scale: f32,
    stroke: Stroke,
    turn: Rot2,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        let from_centre = egui::vec2(x - 12.0, y - 12.0) * self.scale;
        self.centre + self.turn * from_centre
    }
    fn line(&self, points: &[(f32, f32)]) {
        let points: Vec<Pos2> = points.iter().map(|(x, y)| self.at(*x, *y)).collect();
        for pair in points.windows(2) {
            if let [from, to] = pair {
                brand::round_line(self.painter, *from, *to, self.stroke);
            }
        }
    }
    fn closed(&self, points: &[(f32, f32)]) {
        let mut round = points.to_vec();
        round.extend(points.first());
        self.line(&round);
    }
    fn circle(&self, x: f32, y: f32, r: f32) {
        self.painter
            .circle_stroke(self.at(x, y), r * self.scale, self.stroke);
    }
    fn dot(&self, x: f32, y: f32, r: f32) {
        self.painter
            .circle_filled(self.at(x, y), r * self.scale, self.stroke.color);
    }
    /// Angles in turns, clockwise, starting at three o'clock.
    fn arc(&self, x: f32, y: f32, r: f32, from: f32, to: f32) {
        let points: Vec<Pos2> = (0u8..=16)
            .map(|i| {
                let turn = from + (to - from) * f32::from(i) / 16.0;
                let (sin, cos) = (turn * TAU).sin_cos();
                self.at(x + r * cos, y + r * sin)
            })
            .collect();
        for end in [points.first(), points.last()].into_iter().flatten() {
            brand::round_end(self.painter, *end, self.stroke);
        }
        self.painter.add(Shape::line(points, self.stroke));
    }
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        self.painter.rect_stroke(
            Rect::from_min_max(self.at(x0, y0), self.at(x1, y1)),
            radius * self.scale,
            self.stroke,
            egui::StrokeKind::Middle,
        );
    }
}

fn pen(painter: &Painter, rect: Rect, colour: Color32, turn: f32) -> Pen<'_> {
    let scale = rect.width().min(rect.height()) / 24.0;
    Pen {
        painter,
        centre: rect.center(),
        scale,
        stroke: Stroke::new((2.3 * scale).max(1.5), colour),
        turn: Rot2::from_angle(turn),
    }
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, colour: Color32) {
    paint_turned(painter, rect, icon, colour, 0.0);
}

/// A check mark of which only the first part is drawn, from 0 to 1.
pub fn paint_check(painter: &Painter, rect: Rect, colour: Color32, part: f32) {
    let pen = pen(painter, rect, colour, 0.0);
    let (start, corner, end) = ((4.5, 12.5), (9.8, 17.8), (19.5, 6.8));
    let between = |a: (f32, f32), b: (f32, f32), t: f32| {
        let t = t.clamp(0.0, 1.0);
        (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
    };
    // The short stroke is about a third of the way.
    if part < 0.35 {
        pen.line(&[start, between(start, corner, part / 0.35)]);
    } else {
        pen.line(&[start, corner, between(corner, end, (part - 0.35) / 0.65)]);
    }
}

/// `turn` is in radians, clockwise. Meant for icons without boxes, which do not turn.
#[allow(clippy::too_many_lines)]
pub fn paint_turned(painter: &Painter, rect: Rect, icon: Icon, colour: Color32, turn: f32) {
    let pen = pen(painter, rect, colour, turn);
    let scale = pen.scale;
    match icon {
        Icon::Home => {
            pen.line(&[(3.5, 11.0), (12.0, 3.5), (20.5, 11.0)]);
            pen.line(&[(5.5, 9.5), (5.5, 20.0), (18.5, 20.0), (18.5, 9.5)]);
            pen.line(&[(10.0, 20.0), (10.0, 14.0), (14.0, 14.0), (14.0, 20.0)]);
        }
        Icon::Compare => {
            pen.rect(3.0, 4.0, 21.0, 20.0, 2.0);
            pen.line(&[(3.0, 9.5), (21.0, 9.5)]);
            pen.line(&[(10.0, 4.0), (10.0, 20.0)]);
            pen.line(&[(13.0, 14.8), (14.8, 16.5), (18.0, 13.0)]);
        }
        Icon::Faders => {
            for (x, y) in [(5.0, 15.0), (12.0, 8.0), (19.0, 13.0)] {
                pen.line(&[(x, 3.5), (x, y - 2.0)]);
                pen.line(&[(x, y + 2.0), (x, 20.5)]);
                pen.rect(x - 2.6, y - 2.0, x + 2.6, y + 2.0, 1.0);
            }
        }
        Icon::Folder => pen.closed(&[
            (3.0, 5.0),
            (9.5, 5.0),
            (11.5, 7.5),
            (21.0, 7.5),
            (21.0, 19.0),
            (3.0, 19.0),
        ]),
        Icon::Plug => {
            pen.line(&[(8.5, 3.0), (8.5, 7.5)]);
            pen.line(&[(15.5, 3.0), (15.5, 7.5)]);
            pen.line(&[(5.5, 7.5), (18.5, 7.5)]);
            pen.line(&[(6.5, 7.5), (6.5, 10.5)]);
            pen.line(&[(17.5, 7.5), (17.5, 10.5)]);
            pen.arc(12.0, 10.5, 5.5, 0.0, 0.5);
            pen.line(&[(12.0, 16.0), (12.0, 21.0)]);
        }
        Icon::Gear => {
            pen.circle(12.0, 12.0, 3.2);
            pen.circle(12.0, 12.0, 6.8);
            for i in 0u8..8 {
                let (sin, cos) = (f32::from(i) * PI / 4.0).sin_cos();
                pen.line(&[
                    (12.0 + 6.8 * cos, 12.0 + 6.8 * sin),
                    (12.0 + 9.6 * cos, 12.0 + 9.6 * sin),
                ]);
            }
        }
        Icon::Pause => {
            for x in [6.0, 14.0] {
                painter.rect_filled(
                    Rect::from_min_max(pen.at(x, 5.0), pen.at(x + 4.0, 19.0)),
                    scale,
                    colour,
                );
            }
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![pen.at(7.0, 4.5), pen.at(19.5, 12.0), pen.at(7.0, 19.5)],
                colour,
                Stroke::NONE,
            ));
        }
        Icon::Lock => {
            pen.rect(5.0, 10.5, 19.0, 20.5, 2.0);
            pen.line(&[(8.0, 10.5), (8.0, 7.5)]);
            pen.line(&[(16.0, 10.5), (16.0, 7.5)]);
            pen.arc(12.0, 7.5, 4.0, 0.5, 1.0);
            pen.dot(12.0, 15.5, 1.5);
        }
        Icon::Shield | Icon::ShieldOff => {
            pen.closed(&[
                (12.0, 2.8),
                (20.0, 5.8),
                (20.0, 11.5),
                (17.0, 17.5),
                (12.0, 21.2),
                (7.0, 17.5),
                (4.0, 11.5),
                (4.0, 5.8),
            ]);
            if icon == Icon::Shield {
                pen.line(&[(8.3, 12.0), (11.0, 14.7), (15.8, 9.3)]);
            }
        }
        Icon::Check => pen.line(&[(4.5, 12.5), (9.8, 17.8), (19.5, 6.8)]),
        Icon::CheckCircle => {
            pen.circle(12.0, 12.0, 9.0);
            pen.line(&[(7.8, 12.3), (10.8, 15.2), (16.2, 9.2)]);
        }
        Icon::Cross => {
            pen.line(&[(6.0, 6.0), (18.0, 18.0)]);
            pen.line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::Warning => {
            pen.closed(&[(12.0, 3.5), (21.5, 20.0), (2.5, 20.0)]);
            pen.line(&[(12.0, 9.5), (12.0, 14.0)]);
            pen.dot(12.0, 17.0, 1.3);
        }
        Icon::Problem => {
            pen.closed(&[
                (8.2, 3.0),
                (15.8, 3.0),
                (21.0, 8.2),
                (21.0, 15.8),
                (15.8, 21.0),
                (8.2, 21.0),
                (3.0, 15.8),
                (3.0, 8.2),
            ]);
            pen.line(&[(12.0, 7.0), (12.0, 13.0)]);
            pen.dot(12.0, 16.6, 1.3);
        }
        Icon::Info => {
            pen.circle(12.0, 12.0, 9.0);
            pen.line(&[(12.0, 11.0), (12.0, 17.0)]);
            pen.dot(12.0, 7.6, 1.3);
        }
        Icon::Question => {
            pen.circle(12.0, 12.0, 9.0);
            pen.arc(12.0, 9.6, 2.8, 0.5, 1.15);
            pen.line(&[(13.7, 11.8), (12.0, 13.4), (12.0, 14.4)]);
            pen.dot(12.0, 17.2, 1.2);
        }
        Icon::Copy => {
            pen.rect(9.0, 9.0, 20.5, 20.5, 2.5);
            pen.line(&[(3.5, 15.0), (3.5, 6.0)]);
            pen.arc(6.0, 6.0, 2.5, 0.5, 0.75);
            pen.line(&[(6.0, 3.5), (15.0, 3.5)]);
        }
        Icon::Search => {
            pen.circle(10.5, 10.5, 6.5);
            pen.line(&[(15.3, 15.3), (20.5, 20.5)]);
        }
        Icon::Refresh => {
            pen.arc(11.5, 12.0, 8.0, 0.054, 0.875);
            pen.line(&[(17.16, 6.34), (21.0, 10.0)]);
            pen.line(&[(21.0, 4.5), (21.0, 10.0), (15.5, 10.0)]);
        }
        Icon::Download | Icon::Upload => {
            pen.line(&[(4.0, 16.0), (4.0, 20.0), (20.0, 20.0), (20.0, 16.0)]);
            pen.line(&[(12.0, 3.5), (12.0, 15.5)]);
            if icon == Icon::Download {
                pen.line(&[(7.0, 10.5), (12.0, 15.5), (17.0, 10.5)]);
            } else {
                pen.line(&[(7.0, 8.5), (12.0, 3.5), (17.0, 8.5)]);
            }
        }
        Icon::Trash => {
            pen.line(&[(4.0, 6.5), (20.0, 6.5)]);
            pen.line(&[(9.0, 6.5), (9.0, 3.5), (15.0, 3.5), (15.0, 6.5)]);
            pen.line(&[(6.0, 6.5), (7.0, 20.5), (17.0, 20.5), (18.0, 6.5)]);
            pen.line(&[(10.0, 10.5), (10.3, 16.5)]);
            pen.line(&[(14.0, 10.5), (13.7, 16.5)]);
        }
        Icon::Undo => {
            pen.line(&[(8.5, 4.0), (4.0, 8.5), (8.5, 13.0)]);
            pen.line(&[(4.0, 8.5), (14.5, 8.5)]);
            pen.arc(14.5, 13.75, 5.25, -0.25, 0.25);
            pen.line(&[(14.5, 19.0), (9.0, 19.0)]);
        }
        Icon::Person => {
            pen.circle(12.0, 8.0, 4.0);
            pen.arc(12.0, 21.0, 7.5, 0.5, 1.0);
        }
        Icon::People => {
            pen.circle(9.0, 8.5, 3.6);
            pen.arc(9.0, 20.0, 6.0, 0.5, 1.0);
            pen.arc(15.8, 8.5, 3.4, 0.72, 1.2);
            pen.arc(16.0, 20.0, 5.5, 0.78, 1.0);
        }
        Icon::Eye => {
            pen.arc(12.0, 18.0, 11.0, 0.595, 0.905);
            pen.arc(12.0, 6.0, 11.0, 0.095, 0.405);
            pen.circle(12.0, 12.0, 2.8);
        }
        Icon::ChevronDown => pen.line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
        Icon::ChevronUp => pen.line(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
        Icon::Plus => {
            pen.line(&[(12.0, 5.0), (12.0, 19.0)]);
            pen.line(&[(5.0, 12.0), (19.0, 12.0)]);
        }
        Icon::Leave => {
            pen.line(&[(13.0, 4.0), (5.0, 4.0), (5.0, 20.0), (13.0, 20.0)]);
            pen.line(&[(10.0, 12.0), (20.5, 12.0)]);
            pen.line(&[(16.0, 7.5), (20.5, 12.0), (16.0, 16.5)]);
        }
        Icon::Project => {
            pen.closed(&[
                (5.0, 3.0),
                (14.5, 3.0),
                (19.0, 7.5),
                (19.0, 21.0),
                (5.0, 21.0),
            ]);
            pen.line(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)]);
            pen.line(&[(8.5, 17.0), (8.5, 14.0)]);
            pen.line(&[(12.0, 17.0), (12.0, 11.5)]);
            pen.line(&[(15.5, 17.0), (15.5, 13.0)]);
        }
        Icon::Sample => {
            for (x, half) in [
                (3.5, 2.0),
                (7.75, 5.5),
                (12.0, 9.0),
                (16.25, 4.5),
                (20.5, 2.0),
            ] {
                pen.line(&[(x, 12.0 - half), (x, 12.0 + half)]);
            }
        }
        Icon::Send => {
            pen.closed(&[(3.5, 4.5), (21.0, 12.0), (3.5, 19.5), (6.0, 12.0)]);
            pen.line(&[(6.0, 12.0), (13.0, 12.0)]);
        }
        Icon::Blocked => {
            pen.circle(12.0, 12.0, 9.0);
            pen.line(&[(5.8, 5.8), (18.2, 18.2)]);
        }
        Icon::More => {
            for x in [5.0, 12.0, 19.0] {
                pen.dot(x, 12.0, 1.9);
            }
        }
        Icon::Clock => {
            pen.circle(12.0, 12.0, 9.0);
            pen.line(&[(12.0, 6.5), (12.0, 12.0), (16.0, 14.3)]);
        }
        Icon::Swap => {
            pen.line(&[(4.0, 8.0), (19.5, 8.0)]);
            pen.line(&[(15.5, 4.0), (19.5, 8.0), (15.5, 12.0)]);
            pen.line(&[(20.0, 16.0), (4.5, 16.0)]);
            pen.line(&[(8.5, 12.0), (4.5, 16.0), (8.5, 20.0)]);
        }
        Icon::Activity => pen.line(&[
            (2.5, 12.0),
            (7.0, 12.0),
            (10.0, 4.5),
            (14.0, 19.5),
            (17.0, 12.0),
            (21.5, 12.0),
        ]),
        Icon::Note => {
            pen.closed(&[
                (3.5, 4.5),
                (20.5, 4.5),
                (20.5, 16.0),
                (11.0, 16.0),
                (6.5, 20.5),
                (6.5, 16.0),
                (3.5, 16.0),
            ]);
        }
    }
}
