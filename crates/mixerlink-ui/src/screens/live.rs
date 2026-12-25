//! Who is here, what they change, and what they may touch.

use crate::app::{Confirm, Cx, heading, page, role_meaning};
use crate::icons::{self, Icon};
use crate::motion;
use crate::screens::home::role_picker;
use crate::theme::{self, Palette, S1, S2, S3, S4, mix};
use crate::widgets::{self, Btn, safe};
use egui::{
    Color32, DragValue, FontId, Label, Rect, ScrollArea, Sense, Stroke, Ui, Vec2, WidgetInfo, pos2,
    vec2,
};
use mixerlink_app::api::{
    ActivityItem, ActivityKind, AppCommand, EditOutcome, LockTarget, PeerView, Phase,
};
use mixerlink_proto::PeerId;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::{Note, Role};
use mixerlink_proto::daw::ParamGroup;
use mixerlink_proto::limits::{MAX_CHANNEL, MAX_MIXER_TRACK, MAX_NOTE};
use std::collections::HashMap;

/// Height of a line in the activity list.
pub const ROW: f32 = 34.0;

/// Notices when lines are added to the activity list.
#[derive(Debug, Default)]
pub struct NewRows {
    /// Time of the newest activity that was drawn.
    newest_ms: Option<u64>,
    /// How many rows came in last, and when.
    arrived: Option<(usize, f64)>,
}

#[derive(Debug)]
pub struct State {
    note: String,
    lock_channel: bool,
    lock_number: u16,
    /// What the role menus show while they are open.
    roles: HashMap<PeerId, Role>,
    rows: NewRows,
}

impl Default for State {
    fn default() -> Self {
        Self {
            note: String::new(),
            lock_channel: false,
            lock_number: 1,
            roles: HashMap::new(),
            rows: NewRows::default(),
        }
    }
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    page(ui, "live", |ui| {
        heading(ui, "Live session", "", |ui| {
            let depth = cx.snap.sync.undo_depth;
            if ui
                .add_enabled(depth > 0, Btn::new("Undo last remote edit").icon(Icon::Undo))
                .on_hover_text(format!(
                    "Puts back the values from before the latest change somebody else made. {depth} steps available."
                ))
                .on_disabled_hover_text("There is no remote edit to undo.")
                .clicked()
            {
                cx.send(AppCommand::UndoLastRemoteBatch);
            }
        });
        if !cx.snap.phase.in_room() {
            widgets::card(ui, |ui| {
                widgets::empty(
                    ui,
                    Icon::People,
                    "You are not in a room",
                    "Create or join a room first. Live edits and people show up here.",
                );
                ui.vertical_centered(|ui| {
                    if ui.add(Btn::new("Go to Home").primary()).clicked() {
                        *cx.go = crate::app::Screen::Home;
                    }
                    ui.add_space(S4);
                });
            });
            return;
        }
        notices(ui, cx);
        ui.add_space(S1);
        let peers = &cx.snap.peers;
        widgets::grid(ui, 250.0, peers.len(), |ui, index| {
            if let Some(peer) = peers.get(index) {
                ui.push_id(peer.id, |ui| peer_card(ui, cx, state, peer));
            }
        });
        if ui.available_width() >= 760.0 {
            let side = 320.0;
            let main = ui.available_width() - side - S3;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = S3;
                ui.vertical(|ui| {
                    ui.set_width(main);
                    activity_card(ui, cx, state);
                });
                ui.vertical(|ui| {
                    ui.set_width(side);
                    control_cards(ui, cx, state);
                });
            });
        } else {
            activity_card(ui, cx, state);
            control_cards(ui, cx, state);
        }
    });
}

fn notices(ui: &mut Ui, cx: &mut Cx<'_>) {
    if let Some(count) = cx.snap.sync.pending_snapshot {
        let places = if count == 1 { "place" } else { "places" };
        let text = format!(
            "The room's mixer differs from your open project in {count} {places}. Nothing changes until you choose."
        );
        widgets::banner(ui, Severity::Warning, &text, |ui| {
            widgets::row(ui, |ui| {
                if ui
                    .add(
                        Btn::new("Use the room's values")
                            .icon(Icon::Download)
                            .primary(),
                    )
                    .on_hover_text("Writes the room's values into your open project.")
                    .clicked()
                {
                    cx.send(AppCommand::ResolveSnapshot { apply: true });
                }
                if ui
                    .add(Btn::new("Keep mine"))
                    .on_hover_text("Leaves your project as it is. New edits still arrive.")
                    .clicked()
                {
                    cx.send(AppCommand::ResolveSnapshot { apply: false });
                }
            });
        });
    }
    if cx.snap.sync.paused {
        widgets::banner(
            ui,
            Severity::Info,
            "Sync is paused. Your edits stay on this PC and edits from others are not applied.",
            |_| {},
        );
    }
    if cx.snap.phase == Phase::Reconnecting {
        widgets::banner(
            ui,
            Severity::Warning,
            "The connection was lost. MixerLink keeps trying.",
            |_| {},
        );
    }
}

// ---- people ----------------------------------------------------------------

fn peer_status(p: &Palette, peer: &PeerView) -> (Icon, Color32, &'static str) {
    if peer.status.paused {
        (Icon::Pause, p.warn, "Paused")
    } else if !peer.status.bridge_connected {
        (Icon::Warning, p.warn, "FL Studio not linked")
    } else if peer.status.dry_run {
        (Icon::Eye, p.info, "Preview only")
    } else {
        (Icon::CheckCircle, p.ok, "In sync")
    }
}

fn peer_card(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, peer: &PeerView) {
    let p = Palette::of(ui);
    let i_am_host = cx.snap.phase == Phase::Hosting;
    let name = safe(&peer.name);
    let seen = motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
    ui.multiply_opacity(seen);
    widgets::card(ui, |ui| {
        widgets::sides(
            ui,
            |ui| {
                widgets::person_tag(ui, &name, theme::peer_colour(peer.color), 42.0);
                ui.add_space(S1);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    widgets::cut(ui, theme::bold(name.as_str()));
                    status_line(ui, peer);
                });
            },
            |ui| {
                if peer.is_me {
                    widgets::chip(ui, None, "You", p.accent);
                } else if i_am_host {
                    manage_menu(ui, cx, peer, &name);
                }
            },
        );
        widgets::sides(
            ui,
            |ui| {
                if i_am_host && !peer.is_me {
                    let shown = state.roles.entry(peer.id).or_insert(peer.role);
                    role_picker(ui, "role", shown, 104.0)
                        .accessible_name(format!("Role of {name}"))
                        .on_hover_text(role_meaning(peer.role));
                    if *shown != peer.role {
                        cx.out.push(AppCommand::SetRole {
                            peer: peer.id,
                            role: *shown,
                        });
                    }
                    // The menu follows the engine again on the next frame.
                    state.roles.remove(&peer.id);
                } else {
                    ui.set_min_height(32.0);
                    widgets::chip(ui, Some(Icon::Person), peer.role.label(), p.text)
                        .on_hover_text(role_meaning(peer.role));
                }
            },
            |ui| {
                if let Some(loss) = peer.loss_permille {
                    // Whole percent are enough; small losses are shown as below 1.
                    let percent = match loss {
                        0 => "0 %".to_owned(),
                        1..=9 => "< 1 %".to_owned(),
                        _ => format!("{} %", loss / 10),
                    };
                    widgets::explained(
                        ui,
                        &format!("{percent} loss"),
                        "How many network packets got lost and had to be sent again. Below 1 % is fine.",
                    );
                }
                if let Some(rtt) = peer.rtt_ms {
                    widgets::explained(
                        ui,
                        &format!("{rtt} ms"),
                        "Round trip: how long a message takes to this person and back. Below 50 ms feels instant.",
                    );
                }
            },
        );
    });
}

/// How the connection to this person and their FL Studio is doing.
pub fn status_line(ui: &mut Ui, peer: &PeerView) {
    let p = Palette::of(ui);
    let (icon, colour, word) = peer_status(&p, peer);
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 18.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S1;
            widgets::icon(ui, icon, 13.0, colour);
            widgets::cut(ui, theme::small(word).color(p.muted));
        });
    });
}

fn manage_menu(ui: &mut Ui, cx: &mut Cx<'_>, peer: &PeerView, name: &str) {
    let label = format!("Remove or ban {name}");
    let button = ui.add(Btn::new(&label).icon(Icon::More).icon_only().quiet());
    widgets::menu(&button, |ui| {
        if ui
            .add(Btn::new("Remove from room").icon(Icon::Leave).entry())
            .clicked()
        {
            *cx.confirm = Some(Confirm {
                title: format!("Remove {name}?"),
                body: "They are disconnected now. With the room code they can ask to join again."
                    .into(),
                action: "Remove",
                command: AppCommand::Kick(peer.id),
            });
            ui.close();
        }
        if ui
            .add(
                Btn::new("Ban this device")
                    .icon(Icon::Blocked)
                    .danger()
                    .entry(),
            )
            .clicked()
        {
            *cx.confirm = Some(Confirm {
                title: format!("Ban {name}?"),
                body: "They are disconnected, and this device is turned away from now on. A new installation of MixerLink counts as a new device, so use a new room code too."
                    .into(),
                action: "Ban",
                command: AppCommand::Ban(peer.id),
            });
            ui.close();
        }
    });
}

// ---- activity --------------------------------------------------------------

fn activity_card(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    widgets::card(ui, |ui| {
        widgets::card_heading(ui, "Activity", "");
        note_box(ui, cx, state);
        let items = &cx.snap.activity;
        if items.is_empty() {
            widgets::empty(
                ui,
                Icon::Activity,
                "Nothing has changed yet",
                "Move a fader in FL Studio. The change shows up here for everyone.",
            );
            return;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let slide = slide_of_new_rows(ui, &mut state.rows, items);
        let height = (ui.ctx().content_rect().height() - 330.0).clamp(280.0, 620.0);
        ScrollArea::vertical()
            .id_salt("activity")
            .max_height(height)
            .auto_shrink([false, false])
            .show_rows(ui, ROW, items.len(), |ui, range| {
                for index in range {
                    // Newest on top.
                    let item = items
                        .len()
                        .checked_sub(index + 1)
                        .and_then(|i| items.get(i));
                    if let Some(item) = item {
                        activity_row(ui, cx, item, &slide, index);
                    }
                }
            });
    });
}

/// Where the rows are while new ones push in from the top.
#[derive(Debug)]
pub struct Slide {
    /// Points the rows still have to move down.
    up: f32,
    new_rows: usize,
    /// How strongly the new rows are still marked, from 1 to 0.
    mark: f32,
}

pub fn slide_of_new_rows(ui: &Ui, state: &mut NewRows, items: &[ActivityItem]) -> Slide {
    const MOST: usize = 6;
    const MARKED: f32 = 0.9;
    let ctx = ui.ctx();
    let now = ui.input(|i| i.time);
    let newest = items.last().map(|item| item.at_unix_ms);
    if let (Some(before), Some(newest)) = (state.newest_ms, newest)
        && newest > before
    {
        let fresh = items.iter().rev().take(MOST);
        let count = fresh.filter(|item| item.at_unix_ms > before).count();
        state.arrived = Some((count, now));
    }
    state.newest_ms = newest;
    let still = Slide {
        up: 0.0,
        new_rows: 0,
        mark: 0.0,
    };
    let Some((new_rows, since)) = state.arrived.filter(|_| motion::enabled(ctx)) else {
        return still;
    };
    #[allow(clippy::cast_possible_truncation)]
    let age = (now - since) as f32;
    if age >= MARKED {
        state.arrived = None;
        return still;
    }
    ctx.request_repaint();
    let t = egui::emath::easing::cubic_out((age / motion::MOVE).min(1.0));
    #[allow(clippy::cast_precision_loss)]
    let height = new_rows as f32 * ROW;
    Slide {
        up: height * (1.0 - t),
        new_rows,
        mark: 1.0 - age / MARKED,
    }
}

fn note_box(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    ui.horizontal(|ui| {
        let send_width = 92.0;
        let width = (ui.available_width() - send_width - S2).max(80.0);
        let mut submitted = false;
        ui.allocate_ui(vec2(width, 34.0), |ui| {
            let hint = "Write a note to everyone";
            let response = widgets::text_box(ui, &mut state.note, hint, MAX_NOTE)
                .accessible_name("Note to everyone");
            submitted = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        let note = Note::clean(&state.note);
        let button = Btn::new("Send").icon(Icon::Send);
        let clicked = ui.add_enabled(!note.is_empty(), button).clicked();
        if (clicked || submitted) && !note.is_empty() {
            cx.send(AppCommand::SendNote(note));
            state.note.clear();
        }
    });
    ui.add_space(S2);
}

fn outcome_look(p: &Palette, outcome: EditOutcome) -> (Icon, Color32, &'static str) {
    match outcome {
        // The normal case stays quiet, so the others stand out.
        EditOutcome::Applied => (Icon::Check, p.muted, "Applied"),
        EditOutcome::Locked => (Icon::Lock, p.warn, "Locked by you"),
        EditOutcome::DryRun => (Icon::Eye, p.info, "Preview only"),
        EditOutcome::Refused => (Icon::Blocked, p.bad, "Refused by FL"),
    }
}

pub fn activity_row(ui: &mut Ui, cx: &Cx<'_>, item: &ActivityItem, slide: &Slide, index: usize) {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let peer = item
        .peer
        .and_then(|id| cx.snap.peers.iter().find(|p| p.id == id));
    let who = match (item.peer, peer) {
        (_, Some(peer)) if peer.is_me => "You".to_owned(),
        (_, Some(peer)) => safe(&peer.name),
        (Some(_), None) => "Someone who left".to_owned(),
        (None, None) => "MixerLink".to_owned(),
    };
    let (what, end) = match &item.kind {
        ActivityKind::Edit {
            key,
            old,
            new,
            outcome,
        } => {
            let old = old
                .as_ref()
                .map(|o| format!("{} → ", safe(o)))
                .unwrap_or_default();
            (
                format!("{}: {old}{}", key.label(), safe(new)),
                Some(outcome_look(&p, *outcome)),
            )
        }
        ActivityKind::Note(text) => (safe(text), Some((Icon::Note, p.info, "Note"))),
        ActivityKind::Info(text) => (safe(text), None),
        ActivityKind::Warning(text) => (safe(text), Some((Icon::Warning, p.warn, "Warning"))),
    };
    let when = widgets::ago(cx.now_ms, item.at_unix_ms);
    let full = format!("{who}, {when}. {what}");
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, &full));

    let painter = ui.painter();
    // Only the picture slides; what can be pointed at is in place at once.
    let rect = rect.translate(vec2(0.0, -slide.up));
    if index < slide.new_rows {
        let mark = mix(p.card, p.accent, 0.22).gamma_multiply(slide.mark);
        painter.rect_filled(rect, 8.0, mark);
    }
    if response.hovered() {
        painter.rect_filled(rect, 8.0, p.raised);
    } else {
        painter.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, p.line));
    }
    let middle = rect.center().y;
    let text = |x: f32, width: f32, text: &str, font: FontId, colour: Color32| {
        let galley = widgets::one_line(ui, text, font, colour, width);
        painter.galley(pos2(x, middle - galley.size().y / 2.0), galley, colour);
    };
    let wide = rect.width() > 560.0;
    let small = FontId::proportional(theme::SMALL);
    let mut x = rect.left() + S2;
    if wide {
        text(x, 74.0, &when, small.clone(), p.muted);
        x += 78.0;
    }
    let ring = peer.map_or(p.outline, |peer| theme::peer_colour(peer.color));
    painter.circle_stroke(pos2(x + 5.0, middle), 4.0, Stroke::new(2.5, ring));
    x += 16.0;
    let who_width = if wide { 104.0 } else { 78.0 };
    text(x, who_width - 8.0, &who, small.clone(), p.muted);
    x += who_width;
    let end_width = match (&end, wide) {
        (None, _) => 0.0,
        (Some(_), true) => 118.0,
        (Some(_), false) => 24.0,
    };
    text(
        x,
        rect.right() - end_width - x - S2,
        &what,
        FontId::proportional(theme::BODY),
        p.text,
    );
    if let Some((icon, colour, word)) = end {
        let left = rect.right() - end_width;
        let at = Rect::from_center_size(pos2(left + 8.0, middle), Vec2::splat(14.0));
        icons::paint(painter, at, icon, colour);
        if wide {
            text(left + 20.0, end_width - 22.0, word, small, colour);
        }
    }
    response.on_hover_text_at_pointer(full);
}

// ---- controls --------------------------------------------------------------

fn control_cards(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    ui.spacing_mut().item_spacing.y = S3;
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = S2;
        let mut dry_run = cx.snap.sync.dry_run;
        if widgets::switch(ui, &mut dry_run, "Preview only").changed() {
            cx.send(AppCommand::SetDryRun(dry_run));
        }
        widgets::muted_small(
            ui,
            "Incoming edits are listed under Activity, but your project is not changed.",
        );
    });
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = S2;
        locks(ui, cx, state);
    });
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = S2;
        tiers(ui);
    });
}

fn lock_name(target: LockTarget) -> String {
    match target {
        LockTarget::Group(group) => group.label().to_owned(),
        LockTarget::MixerTrack(0) => "Master track".to_owned(),
        LockTarget::MixerTrack(track) => format!("Mixer track {track}"),
        // FL Studio counts channels from 1 on screen and from 0 inside.
        LockTarget::Channel(channel) => format!("Channel {}", u32::from(channel) + 1),
    }
}

fn locks(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    widgets::card_heading(
        ui,
        "Locks",
        "Others cannot change what you lock. This applies only to your project.",
    );
    let locked = &cx.snap.sync.locks;
    let out = &mut *cx.out;
    widgets::choices(ui, |ui| {
        for group in ParamGroup::ALL {
            let target = LockTarget::Group(group);
            let on = locked.contains(&target);
            let button = Btn::new(group.label()).small().selected(on);
            let button = if on { button.icon(Icon::Lock) } else { button };
            if ui.add(button).clicked() {
                out.push(AppCommand::SetLock {
                    target,
                    locked: !on,
                });
            }
        }
    });
    ui.add_space(S1);
    ui.label(theme::small("Lock one track or channel"));
    ui.horizontal(|ui| {
        let shown = if state.lock_channel {
            "Channel"
        } else {
            "Mixer track"
        };
        widgets::dropdown(ui, "lock-kind", 116.0, shown, |ui| {
            ui.selectable_value(&mut state.lock_channel, false, "Mixer track");
            ui.selectable_value(&mut state.lock_channel, true, "Channel");
        })
        .accessible_name("What to lock");
        let range = if state.lock_channel {
            1..=MAX_CHANNEL + 1
        } else {
            0..=MAX_MIXER_TRACK
        };
        ui.add(
            DragValue::new(&mut state.lock_number)
                .range(range)
                .speed(0.1),
        )
        .accessible_name("Track or channel number")
        .on_hover_text("Drag sideways or click to type. Mixer track 0 is the master.");
        if ui.add(Btn::new("Lock").icon(Icon::Lock)).clicked() {
            let target = if state.lock_channel {
                LockTarget::Channel(state.lock_number.saturating_sub(1))
            } else {
                LockTarget::MixerTrack(state.lock_number)
            };
            out.push(AppCommand::SetLock {
                target,
                locked: true,
            });
        }
    });
    let single = locked.iter().filter(|l| !matches!(l, LockTarget::Group(_)));
    ScrollArea::vertical()
        .id_salt("single-locks")
        .max_height(140.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for target in single {
                let id = ui.scope_id().with(("seen", target));
                let seen = motion::appear(ui.ctx(), id, motion::MOVE);
                ui.scope(|ui| {
                    ui.multiply_opacity(seen);
                    widgets::sides(
                        ui,
                        |ui| {
                            let warn = Palette::of(ui).warn;
                            widgets::icon(ui, Icon::Lock, 14.0, warn);
                            widgets::cut(ui, lock_name(*target));
                        },
                        |ui| {
                            ui.push_id(target, |ui| {
                                if widgets::hanging_right(ui, Btn::new("Unlock")).clicked() {
                                    out.push(AppCommand::SetLock {
                                        target: *target,
                                        locked: false,
                                    });
                                }
                            });
                        },
                    );
                });
            }
        });
}

/// What FL Studio lets MixerLink change live, and what it does not.
fn tiers(ui: &mut Ui) {
    let p = Palette::of(ui);
    widgets::card_heading(ui, "What syncs live", "");
    let part = |ui: &mut Ui, icon, colour, title: &str, text: &str| {
        ui.horizontal(|ui| {
            widgets::icon(ui, icon, 16.0, colour);
            ui.add(Label::new(theme::bold(title)).wrap());
        });
        ui.add(Label::new(theme::small(text).color(p.muted)).wrap());
    };
    part(
        ui,
        Icon::Activity,
        p.ok,
        "Live",
        "Transport and tempo, mixer faders and EQ, Channel Rack, step sequencer, pattern and track names, plugin knobs.",
    );
    ui.add_space(S1);
    part(
        ui,
        Icon::Project,
        p.info,
        "In the project file only",
        "Piano roll notes, playlist clips, automation, effect routing, samples, and adding or removing plugins. FL Studio does not let other programs change these, so send the project under Files.",
    );
}
