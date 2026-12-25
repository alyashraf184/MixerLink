//! The parts of Home that fill the window with what is going on: the latest activity, tiles
//! that lead to the other pages, and what to know before the first session.

use crate::app::{Cx, Screen, page_height};
use crate::brand::{self, Rings};
use crate::icons::{self, Icon};
use crate::motion;
use crate::screens::link::ready_knob;
use crate::screens::live::{self, NewRows, ROW};
use crate::theme::{self, Palette, S1, S2, S3, S4, mix};
use crate::widgets::{self, Btn, safe};
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align, Color32, FontId, Label, Layout, Rect, Sense, Stroke, TextFormat, Ui, Vec2, WidgetInfo,
    pos2, vec2,
};
use mixerlink_app::api::{AppSnapshot, BridgeState, HealthState, TransferState};

/// Below this width everything stands in one column.
const TWO_COLUMNS: f32 = 772.0;
const LOWEST_TILE: f32 = 84.0;

/// The height between here and the bottom of the window.
pub fn space_below(ui: &Ui) -> f32 {
    let used = ui.cursor().top() - ui.min_rect().top();
    // One point less, or rounding would bring up a scroll bar.
    (page_height(ui) - used - S3 - S4).floor() - 1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    /// As wide as two of three columns.
    Main,
    Side,
}

/// Two parts next to each other that reach down to the bottom of the window. `add` draws one
/// of them in the given height, and returns the least height it needs.
pub fn main_and_side(
    ui: &mut Ui,
    id_salt: &str,
    lowest: f32,
    mut add: impl FnMut(&mut Ui, Part, f32) -> f32,
) {
    let id = ui.scope_id().with(("main-and-side", id_salt));
    let whole = ui.available_width();
    if whole < TWO_COLUMNS {
        for (part, height) in [(Part::Main, lowest), (Part::Side, 0.0)] {
            ui.push_id((id, part), |ui| add(ui, part, height));
        }
        return;
    }
    // What the two needed in the last frame.
    let needed = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let height = space_below(ui).max(lowest).max(needed);
    let column = (whole - 2.0 * S3) / 3.0;
    let mut now = 0.0_f32;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = S3;
        for (part, width) in [(Part::Main, 2.0 * column + S3), (Part::Side, column)] {
            let layout = Layout::top_down(Align::Min);
            ui.allocate_ui_with_layout(vec2(width, height), layout, |ui| {
                ui.set_width(width);
                ui.push_id(part, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(S3);
                    now = now.max(add(ui, part, height));
                });
            });
        }
    });
    if (now - needed).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint();
    }
}

// ---- activity --------------------------------------------------------------

/// The newest lines of the activity list, as many as fit.
pub fn activity(ui: &mut Ui, cx: &mut Cx<'_>, rows: &mut NewRows, height: f32) -> f32 {
    const LOWEST: f32 = 230.0;
    let fill = Palette::of(ui).card;
    let bottom = ui.cursor().top() + height.max(LOWEST);
    widgets::card_down_to(ui, bottom, fill, |ui, end| {
        if widgets::card_heading_with(ui, "Latest activity", Btn::new("Show all")).clicked() {
            *cx.go = Screen::Live;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let items = &cx.snap.activity;
        let slide = live::slide_of_new_rows(ui, rows, items);
        let room = Rect::from_min_max(ui.cursor().min, pos2(ui.max_rect().right(), end));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let fitting = (room.height() / ROW).max(0.0) as usize;
        ui.scope(|ui| {
            // New rows push in from under the heading.
            ui.set_clip_rect(room.intersect(ui.clip_rect()));
            for (index, item) in items.iter().rev().take(fitting).enumerate() {
                live::activity_row(ui, cx, item, &slide, index);
            }
        });
        more_to_come(ui, end);
        0.0
    });
    LOWEST
}

/// Fills what a short list leaves empty.
fn more_to_come(ui: &mut Ui, end: f32) {
    let p = Palette::of(ui);
    let free = end - ui.cursor().top();
    let picture = ((free - 66.0) * 0.5).min(140.0);
    if picture < 60.0 {
        return;
    }
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = S1;
        ui.add_space((free - picture - 66.0) / 2.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(picture), Sense::hover());
        let track = brand::quiet_track(&p);
        Rings::linked(track, p.muted).paint(ui.painter(), rect);
        ui.add_space(S2);
        ui.add(Label::new(theme::bold("Every edit shows up here")).wrap());
        widgets::muted(
            ui,
            "Move a fader in FL Studio, and everybody in the room sees who did it.",
        );
    });
}

// ---- tiles -----------------------------------------------------------------

enum Sign {
    Icon(Icon, Color32),
    Knob(f32, Color32),
}

struct Tile {
    to: Screen,
    sign: Sign,
    title: &'static str,
    value: String,
    hint: String,
}

fn tiles(p: &Palette, snap: &AppSnapshot) -> [Tile; 4] {
    [
        fl_studio(p, snap),
        setup_match(p, snap),
        files(p, snap),
        edits(p, snap),
    ]
}

fn fl_studio(p: &Palette, snap: &AppSnapshot) -> Tile {
    let (icon, colour, value, hint) = match snap.bridge.state {
        BridgeState::Connected => {
            let hint = snap.bridge.last_ping_ms.map_or_else(
                || "FL Studio is answering".to_owned(),
                |ms| format!("Answers in {ms:.1} ms"),
            );
            (Icon::Plug, p.ok, "Linked", hint)
        }
        BridgeState::WaitingForScript => (
            Icon::Clock,
            p.warn,
            "Waiting",
            "FL Studio has not answered yet".to_owned(),
        ),
        BridgeState::PortsBusy => (
            Icon::Problem,
            p.bad,
            "Ports busy",
            "Another program uses the MIDI ports".to_owned(),
        ),
        BridgeState::PortsMissing => (
            Icon::Problem,
            p.bad,
            "Not linked",
            "The virtual MIDI ports are missing".to_owned(),
        ),
    };
    Tile {
        to: Screen::Link,
        sign: Sign::Icon(icon, colour),
        title: "FL Studio",
        value: value.to_owned(),
        hint,
    }
}

fn setup_match(p: &Palette, snap: &AppSnapshot) -> Tile {
    let compared = snap.compat.as_ref().filter(|r| r.peers.len() > 1);
    let (sign, value, hint) = match compared {
        Some(report) => {
            let percent = report.third_party_ready_percent.min(100);
            let colour = widgets::share_colour(p, percent);
            (
                Sign::Knob(f32::from(percent) / 100.0, colour),
                format!("{percent} %"),
                "Other plugins shared",
            )
        }
        None => (
            Sign::Icon(Icon::Compare, p.accent),
            "Not compared".to_owned(),
            "Needs somebody else in the room",
        ),
    };
    Tile {
        to: Screen::Matrix,
        sign,
        title: "Setup match",
        value,
        hint: hint.to_owned(),
    }
}

fn files(p: &Palette, snap: &AppSnapshot) -> Tile {
    let count = |wanted: fn(&TransferState) -> bool| {
        let theirs = snap.offers.iter().filter(|o| !o.mine);
        theirs.filter(|o| wanted(&o.state)).count()
    };
    let waiting = count(|s| *s == TransferState::Offered);
    let arriving = count(|s| matches!(s, TransferState::Active { .. }));
    let (colour, value, hint) = match (waiting, arriving) {
        (0, 0) => (
            p.accent,
            "None waiting".to_owned(),
            "Offer a project or samples".to_owned(),
        ),
        (0, n) => (
            p.accent,
            format!("{n} on the way"),
            "Checked when they arrive".to_owned(),
        ),
        (n, _) => (
            p.accent,
            format!("{n} waiting"),
            "Accept or decline them".to_owned(),
        ),
    };
    Tile {
        to: Screen::Files,
        sign: Sign::Icon(Icon::Folder, colour),
        title: "Files",
        value,
        hint,
    }
}

fn edits(p: &Palette, snap: &AppSnapshot) -> Tile {
    let sync = &snap.sync;
    let (icon, colour, hint) = if sync.paused {
        (Icon::Pause, p.warn, "Sync is paused".to_owned())
    } else if sync.undo_depth > 0 {
        let hint = format!("{} of theirs can be undone", sync.undo_depth);
        (Icon::Faders, p.accent, hint)
    } else {
        (Icon::Faders, p.accent, "In this session".to_owned())
    };
    Tile {
        to: Screen::Live,
        sign: Sign::Icon(icon, colour),
        title: "Edits",
        value: format!("{} in, {} out", sync.ops_in, sync.ops_out),
        hint,
    }
}

/// Four tiles that say how things stand and lead to the page about it.
pub fn glance(ui: &mut Ui, cx: &mut Cx<'_>, height: f32) -> f32 {
    let p = Palette::of(ui);
    let width = ui.available_width();
    let columns = if width < 330.0 { 1 } else { 2 };
    let rows = 4 / columns;
    #[allow(clippy::cast_precision_loss)]
    let (across, down) = (columns as f32, rows as f32);
    let lowest = down * LOWEST_TILE + (down - 1.0) * S3;
    let size = vec2(
        (width - (across - 1.0) * S3) / across,
        (height.max(lowest) - (down - 1.0) * S3) / down,
    );
    let tiles = tiles(&p, cx.snap);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(S3);
        for row in tiles.chunks(columns) {
            ui.horizontal(|ui| {
                for tile in row {
                    if draw_tile(ui, &p, tile, size) {
                        *cx.go = tile.to;
                    }
                }
            });
        }
    });
    lowest
}

fn draw_tile(ui: &mut Ui, p: &Palette, tile: &Tile, size: Vec2) -> bool {
    let (whole, response) = ui.allocate_exact_size(size, Sense::click());
    let name = format!("{}: {}. {}", tile.title, tile.value, tile.hint);
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &name));
    let id = response.id;
    let follow = |part: &str, on: bool| motion::ease(ui.ctx(), id.with(part), on, motion::QUICK);
    let lit = follow("hover", response.hovered());
    let pressed = follow("press", response.is_pointer_button_down_on());
    let rect = whole.shrink(1.5 * pressed);
    let painter = ui.painter().with_clip_rect(whole.intersect(ui.clip_rect()));
    painter.rect(
        rect,
        f32::from(theme::CARD_RADIUS),
        mix(p.card, p.raised, lit),
        Stroke::new(1.0, p.edge),
        egui::StrokeKind::Inside,
    );
    let pad = if size.x < 200.0 { 14.0 } else { 20.0 };
    // The sign above three lines of text.
    let tall = size.y >= 2.0 * pad + 108.0;
    let side = if tall {
        (size.y * 0.32).clamp(40.0, 92.0)
    } else {
        40.0
    };
    let sign = if tall {
        rect.left_top() + Vec2::splat(pad)
    } else {
        pos2(rect.left() + pad, rect.center().y - side / 2.0)
    };
    draw_sign(
        ui,
        p,
        &tile.sign,
        Rect::from_min_size(sign, Vec2::splat(side)),
        id,
    );

    let left = if tall { sign.x } else { sign.x + side + S3 };
    let width = rect.right() - pad - left;
    let small = FontId::proportional(theme::SMALL);
    let line = |text: &str, font: FontId, colour: Color32, rows: usize| {
        let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, colour));
        job.wrap = TextWrapping {
            max_width: width.max(0.0),
            max_rows: rows,
            ..TextWrapping::default()
        };
        ui.painter().layout_job(job)
    };
    // Narrow tiles use smaller letters before they cut anything.
    let mut value = line(&tile.value, theme::strong(19.0), p.text, 1);
    for size in [theme::BODY, 12.0] {
        if value.elided {
            value = line(&tile.value, theme::strong(size), p.text, 1);
        }
    }
    let mut lines = vec![line(tile.title, small.clone(), p.muted, 1), value];
    if tall {
        // A second line only where it does not run into the sign.
        let used: f32 = lines.iter().map(|l| l.size().y).sum();
        let room = rect.height() - 2.0 * pad - side - S1 - used;
        let rows = if room >= 2.0 * lines[0].size().y {
            2
        } else {
            1
        };
        lines.push(line(&tile.hint, small, p.muted, rows));
    }
    let height: f32 = lines.iter().map(|l| l.size().y).sum();
    let mut y = if tall {
        rect.bottom() - pad - height
    } else {
        rect.center().y - height / 2.0
    };
    for line in lines {
        let next = y + line.size().y;
        painter.galley(pos2(left, y), line, p.text);
        y = next;
    }
    widgets::focus_ring(ui, &response, whole, f32::from(theme::CARD_RADIUS));
    let clicked = response.clicked();
    if !tall {
        response.on_hover_text(format!("{}. {}", tile.value, tile.hint));
    }
    clicked
}

fn draw_sign(ui: &Ui, p: &Palette, sign: &Sign, rect: Rect, id: egui::Id) {
    let (ctx, painter) = (ui.ctx(), ui.painter());
    match *sign {
        Sign::Icon(icon, colour) => {
            let width = (rect.width() * 0.095).max(2.5);
            let ring = Stroke::new(width, colour);
            painter.circle_stroke(rect.center(), (rect.width() - width) / 2.0, ring);
            icons::paint(painter, rect.shrink(rect.width() * 0.27), icon, colour);
        }
        Sign::Knob(part, colour) => {
            let up = motion::appear(ctx, id.with("up"), motion::TURN);
            let part = motion::glide(ctx, id.with("part"), part, motion::TURN) * up;
            brand::knob(painter, rect, part, colour, brand::quiet_track(p));
        }
    }
}

// ---- before a session ------------------------------------------------------

/// Whether FL Studio and the cables between the two programs are ready.
pub fn ready(ui: &mut Ui, cx: &mut Cx<'_>, height: f32) -> f32 {
    const LOWEST_ROW: f32 = 32.0;
    let p = Palette::of(ui);
    let checks = &cx.snap.health;
    let done = checks.iter().filter(|h| h.state == HealthState::Ok).count();
    let top = ui.cursor().top();
    let natural = widgets::card_down_to(ui, top + height, p.card, |ui, end| {
        let hint = if checks.is_empty() {
            "Not checked yet.".to_owned()
        } else {
            format!("{done} of {} steps are ready.", checks.len())
        };
        widgets::sides(
            ui,
            |ui| {
                ui.vertical(|ui| widgets::card_heading(ui, "Is this PC ready?", &hint));
            },
            |ui| {
                #[allow(clippy::cast_precision_loss)]
                ready_knob(ui, done as f32 / checks.len().max(1) as f32);
            },
        );
        ui.spacing_mut().item_spacing.y = 0.0;
        #[allow(clippy::cast_precision_loss)]
        let count = checks.len().max(1) as f32;
        let button = theme::CONTROL_HEIGHT + S3;
        let row = ((end - ui.cursor().top() - button) / count).clamp(LOWEST_ROW, 74.0);
        for check in checks {
            let (icon, colour, word) = widgets::health_look(&p, check.state);
            ui.scope(|ui| {
                ui.spacing_mut().interact_size.y = row;
                widgets::sides(
                    ui,
                    |ui| {
                        widgets::icon(ui, icon, 18.0, colour);
                        ui.add_space(S1);
                        widgets::cut(ui, safe(&check.title));
                    },
                    |ui| {
                        ui.label(theme::small(word).color(colour));
                    },
                );
            });
        }
        ui.add_space(S3);
        let all = done == checks.len() && !checks.is_empty();
        let open = Btn::new(if all {
            "Open FL Studio link"
        } else {
            "Finish the setup"
        });
        if ui.add(open.icon(Icon::Plug)).clicked() {
            *cx.go = Screen::Link;
        }
        (row - LOWEST_ROW) * count
    });
    natural - top
}

/// Three pictures from an empty room to a shared mix.
pub fn how_it_works(ui: &mut Ui, height: f32) -> f32 {
    const SMALLEST: f32 = 84.0;
    /// Room for the words under a picture.
    const WORDS: f32 = 92.0;
    let steps = [
        (
            "Open a room",
            "One of you creates it. MixerLink makes a code that is the key to the room.",
        ),
        (
            "Share the code",
            "The others join with the code or the invite. You approve each of them.",
        ),
        (
            "Turn a knob",
            "Everybody opens the same project. What one of you moves then moves for all.",
        ),
    ];
    let p = Palette::of(ui);
    let top = ui.cursor().top();
    let natural = widgets::card_down_to(ui, top + height, p.card, |ui, end| {
        widgets::card_heading(ui, "How a session works", "");
        let free = end - ui.cursor().top() - WORDS;
        let columns = ui.available_width() / 3.0;
        let picture = (free * 0.72).min(columns * 0.6).clamp(SMALLEST, 210.0);
        let spare = ((free - picture) / 2.0).max(0.0);
        ui.add_space(spare);
        ui.columns(3, |uis| {
            for (index, (ui, (title, text))) in uis.iter_mut().zip(steps).enumerate() {
                ui.push_id(index, |ui| {
                    ui.spacing_mut().item_spacing.y = S1;
                    ui.vertical_centered(|ui| {
                        step_picture(ui, &p, index, picture);
                        ui.add_space(S3);
                        let title = theme::card_title(format!("{}. {title}", index + 1));
                        ui.add(Label::new(title).wrap());
                        ui.set_max_width(ui.available_width().min(300.0));
                        widgets::muted(ui, text);
                    });
                });
            }
        });
        spare + picture - SMALLEST
    });
    natural - top
}

fn step_picture(ui: &mut Ui, p: &Palette, index: usize, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let id = ui.scope_id().with("picture");
    // The knobs come together when the page opens.
    let up = motion::appear(ui.ctx(), id, motion::TURN);
    let quiet = brand::quiet_track(p);
    let rings = match index {
        // One is there and the other place is free.
        0 => Rings {
            apart: 1.0,
            ..Rings::linked(p.accent_fill, quiet)
        },
        1 => Rings {
            apart: 1.0,
            ..Rings::linked(p.accent_fill, p.text)
        },
        _ => Rings {
            apart: 1.0 - up,
            turned: [0.35 * up; 2],
            ..Rings::linked(p.accent_fill, p.text)
        },
    };
    rings.paint(ui.painter(), rect);
}
