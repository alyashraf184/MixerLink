//! Creating and joining rooms, and letting people in.

use crate::app::{Confirm, Cx, Screen, heading, phase_text, role_meaning};
use crate::icons::Icon;
use crate::theme::{self, Palette, S1, S2, S3, S4};
use crate::widgets::{self, Btn, safe};
use egui::{Color32, ColorImage, ComboBox, Label, TextureHandle, TextureOptions, Ui, Vec2};
use mixerlink_app::api::{AppCommand, DiscoveredRoom, PendingView, Phase, RoomView};
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::Role;
use mixerlink_proto::invite::{Invite, RoomCode};
use mixerlink_proto::{DeviceId, RoomId};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

/// Roles a host can give to others.
pub const GUEST_ROLES: [Role; 3] = [Role::CoOp, Role::Follow, Role::Inspector];

struct Qr {
    text: String,
    texture: TextureHandle,
}

impl std::fmt::Debug for Qr {
    // The text is the invite, which must not end up in a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Qr")
    }
}

#[derive(Default)]
pub struct State {
    room_name: Option<String>,
    guest_role: Option<Role>,
    port: Option<String>,
    advanced: bool,
    by_address: bool,
    invite: String,
    code: String,
    address: String,
    /// The found room whose code is being typed.
    joining: Option<(RoomId, String)>,
    answers: HashMap<DeviceId, (Role, bool)>,
    /// Place of each waiting person in the list, and since when.
    places: HashMap<DeviceId, (usize, f64)>,
    qr: Option<Qr>,
}

impl std::fmt::Debug for State {
    // Room codes and invites are typed here, so nothing is printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State").finish_non_exhaustive()
    }
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    match cx.snap.phase {
        Phase::Idle => lobby(ui, cx, state),
        Phase::Hosting => hosting(ui, cx, state),
        Phase::Joined | Phase::Reconnecting => joined(ui, cx),
        Phase::Opening | Phase::Connecting | Phase::WaitingForApproval => progress(ui, cx),
    }
}

// ---- not in a room ---------------------------------------------------------

fn lobby(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    heading(
        ui,
        "Work on a track together",
        "Open a room for your collaborators on this network, or join theirs.",
        |_| {},
    );
    widgets::grid(ui, 340.0, 2, |ui, index| {
        widgets::card(ui, |ui| {
            if index == 0 {
                create_form(ui, cx, state);
            } else {
                join_form(ui, cx, state);
            }
        });
    });
    widgets::card(ui, |ui| found_rooms(ui, cx, state));
    if !cx.snap.demo {
        ui.add_space(S1);
        widgets::card(ui, |ui| {
            widgets::sides(
                ui,
                |ui| {
                    ui.vertical(|ui| {
                        ui.label(theme::card_title("New here?"));
                        widgets::muted(ui, "Look around with made-up people, plugins and files.");
                    });
                },
                |ui| {
                    if ui.add(Btn::new("Explore demo").icon(Icon::Play)).clicked() {
                        *cx.demo_wanted = true;
                    }
                },
            );
        });
    }
}

fn port_error(text: &str) -> Option<&'static str> {
    match text.trim().parse::<u16>() {
        Ok(1024..) => None,
        _ => Some("Use a number from 1024 to 65535."),
    }
}

fn create_form(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let config = &cx.snap.config;
    widgets::card_heading(
        ui,
        "Create a room",
        "You decide who gets in and what they may do.",
    );
    let name = state
        .room_name
        .get_or_insert_with(|| format!("{}'s room", config.display_name));
    let name_error = name.trim().is_empty().then_some("Give the room a name.");
    widgets::field(ui, "Room name", "", name_error, |ui| {
        widgets::text_box(ui, name, "Late night session", 48)
    });
    let role = state.guest_role.get_or_insert(config.default_role);
    widgets::field(ui, "Role for guests", role_meaning(*role), None, |ui| {
        role_picker(ui, "guest-role", role, 150.0)
    });
    let port = state.port.get_or_insert_with(|| config.port.to_string());
    let chevron = if state.advanced {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    if ui
        .add(Btn::new("Advanced").icon(chevron).quiet().small())
        .clicked()
    {
        state.advanced = !state.advanced;
    }
    let port_problem = port_error(port);
    if state.advanced || port_problem.is_some() {
        widgets::field(
            ui,
            "Network port (UDP)",
            "Change this only if another program already uses it.",
            port_problem,
            |ui| widgets::text_box(ui, port, "47820", 5),
        );
    }
    ui.add_space(S1);
    let ready = name_error.is_none() && port_problem.is_none();
    if ui
        .add_enabled(ready, Btn::new("Create room").icon(Icon::Plus).primary())
        .clicked()
    {
        cx.send(AppCommand::CreateRoom {
            name: name.trim().to_owned(),
            port: port.trim().parse().ok(),
            default_role: *role,
        });
    }
}

fn join_form(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    widgets::card_heading(
        ui,
        "Join a room",
        "Ask the host for an invite or a room code.",
    );
    widgets::row(ui, |ui| {
        if ui
            .add(Btn::new("Invite").small().selected(!state.by_address))
            .clicked()
        {
            state.by_address = false;
        }
        if ui
            .add(
                Btn::new("Code and address")
                    .small()
                    .selected(state.by_address),
            )
            .clicked()
        {
            state.by_address = true;
        }
    });
    if state.by_address {
        let code_ok = RoomCode::parse(&state.code).is_ok();
        let code_error = (!code_ok && !state.code.trim().is_empty())
            .then_some("A code has 12 letters and digits, like K7QF-9M2X-TR4B.");
        widgets::field(ui, "Room code", "", code_error, |ui| {
            widgets::text_box(ui, &mut state.code, "K7QF-9M2X-TR4B", 20)
        });
        let address = parse_address(&state.address, cx.snap.config.port);
        let address_error = (address.is_none() && !state.address.trim().is_empty())
            .then_some("Use an address like 192.168.1.20 or 192.168.1.20:47820.");
        widgets::field(ui, "Host address", "", address_error, |ui| {
            widgets::text_box(ui, &mut state.address, "192.168.1.20", 64)
        });
        ui.add_space(S1);
        let join = Btn::new("Join room").icon(Icon::Send).primary();
        if ui.add_enabled(code_ok && address.is_some(), join).clicked()
            && let Some(addr) = address
        {
            cx.send(AppCommand::JoinAddress {
                addr,
                code: state.code.trim().to_owned(),
            });
        }
    } else {
        let text = state.invite.trim().to_owned();
        let valid = Invite::decode(&text).is_ok();
        let error = (!valid && !text.is_empty())
            .then_some("This invite is not complete. It starts with MXLK1- and has no spaces.");
        widgets::field(
            ui,
            "Invite",
            "Paste the text the host sent you.",
            error,
            |ui| widgets::text_box(ui, &mut state.invite, "MXLK1-...", 400),
        );
        ui.add_space(S1);
        let join = Btn::new("Join room").icon(Icon::Send).primary();
        if ui.add_enabled(valid, join).clicked() {
            cx.send(AppCommand::JoinInvite(text));
        }
    }
    let name = safe(&cx.snap.config.display_name);
    ui.add_space(S1);
    widgets::sides(
        ui,
        |ui| {
            let colour = Palette::of(ui).muted;
            widgets::cut(
                ui,
                theme::small(format!("Others will see you as {name}")).color(colour),
            );
        },
        |ui| {
            if ui.add(Btn::new("Change name").quiet().small()).clicked() {
                *cx.go = Screen::Settings;
            }
        },
    );
}

/// Accepts `192.168.1.20`, `192.168.1.20:47820` and the IPv6 forms.
fn parse_address(text: &str, default_port: u16) -> Option<SocketAddr> {
    let text = text.trim();
    if let Ok(addr) = text.parse::<SocketAddr>() {
        return (addr.port() != 0).then_some(addr);
    }
    let ip: IpAddr = text.parse().ok()?;
    Some(SocketAddr::new(ip, default_port))
}

fn found_rooms(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    widgets::card_heading(ui, "Rooms on this network", "");
    if cx.snap.discovered.is_empty() {
        let next = if cx.snap.config.mdns_enabled {
            "Rooms appear here when somebody on your network opens one. You can also join with an invite."
        } else {
            "Finding rooms is switched off in Settings. You can still join with an invite."
        };
        widgets::empty(ui, Icon::Search, "No rooms found yet", next);
        return;
    }
    for room in &cx.snap.discovered {
        ui.push_id(room.id, |ui| found_room(ui, cx.out, state, room));
    }
}

fn found_room(ui: &mut Ui, out: &mut Vec<AppCommand>, state: &mut State, room: &DiscoveredRoom) {
    let p = Palette::of(ui);
    widgets::sides(
        ui,
        |ui| {
            widgets::icon(ui, Icon::People, 20.0, p.muted);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                widgets::cut(ui, theme::bold(safe(&room.name)));
                let address = room
                    .addrs
                    .first()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                widgets::cut(ui, theme::small(address).color(p.muted));
            });
        },
        |ui| {
            if !room.compatible {
                widgets::chip(
                    ui,
                    Some(Icon::Warning),
                    "Different MixerLink version",
                    p.warn,
                )
                .on_hover_text("Both sides need the same MixerLink version. Update the older one.");
            } else if ui.add(Btn::new("Join")).clicked() {
                state.joining = Some((room.id, String::new()));
            }
        },
    );
    let Some((_, code)) = state.joining.as_mut().filter(|(id, _)| *id == room.id) else {
        return;
    };
    let mut close = false;
    let valid = RoomCode::parse(code).is_ok();
    let error = (!valid && code.trim().len() >= 12)
        .then_some("A code has 12 letters and digits, like K7QF-9M2X-TR4B.");
    widgets::field(ui, "Room code from the host", "", error, |ui| {
        ui.allocate_ui(egui::vec2(ui.available_width().min(320.0), 34.0), |ui| {
            widgets::text_box(ui, code, "K7QF-9M2X-TR4B", 20)
        })
        .inner
    });
    widgets::row(ui, |ui| {
        if ui
            .add_enabled(valid, Btn::new("Join room").icon(Icon::Send).primary())
            .clicked()
        {
            out.push(AppCommand::JoinDiscovered {
                room: room.id,
                code: code.trim().to_owned(),
            });
            close = true;
        }
        if ui.add(Btn::new("Cancel").quiet()).clicked() {
            close = true;
        }
    });
    if close {
        state.joining = None;
    }
}

fn progress(ui: &mut Ui, cx: &mut Cx<'_>) {
    let p = Palette::of(ui);
    let (icon, detail) = match cx.snap.phase {
        Phase::WaitingForApproval => (
            Icon::Clock,
            "The room code was right. The host now decides whether to let you in.",
        ),
        Phase::Connecting => (
            Icon::Plug,
            "Looking for the host and checking the room code.",
        ),
        _ => (Icon::Home, "Preparing an encrypted room on this PC."),
    };
    ui.add_space(S4 * 3.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(440.0);
        widgets::card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(S2);
                widgets::icon(ui, icon, 36.0, p.accent);
                ui.label(theme::card_title(phase_text(cx.snap.phase)));
                widgets::muted(ui, detail);
                if let (Phase::WaitingForApproval, Some(me)) = (cx.snap.phase, cx.snap.my_device) {
                    widgets::muted(ui, format!("Your device number: {}", me.code()));
                }
                ui.add_space(S2);
                if ui.add(Btn::new("Cancel").icon(Icon::Cross)).clicked() {
                    cx.send(AppCommand::LeaveRoom);
                }
                ui.add_space(S1);
            });
        });
    });
}

// ---- hosting ---------------------------------------------------------------

fn leave_button(ui: &mut Ui, cx: &mut Cx<'_>, label: &str, title: &str, body: &str) {
    if ui.add(Btn::new(label).icon(Icon::Leave)).clicked() {
        *cx.confirm = Some(Confirm {
            title: title.into(),
            body: body.into(),
            action: if cx.snap.phase == Phase::Hosting {
                "Close room"
            } else {
                "Leave room"
            },
            command: AppCommand::LeaveRoom,
        });
    }
}

fn hosting(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let known = &cx.snap.pending;
    state
        .answers
        .retain(|id, _| known.iter().any(|p| p.device == *id));
    state
        .places
        .retain(|id, _| known.iter().any(|p| p.device == *id));
    heading(ui, "Your room is open", "", |ui| {
        leave_button(
            ui,
            cx,
            "Close room",
            "Close the room?",
            "Everyone is disconnected. Files that are still being sent will stop.",
        );
    });
    widgets::grid(ui, 380.0, 2, |ui, index| {
        if index == 0 {
            if let Some(room) = &cx.snap.room {
                widgets::card(ui, |ui| invite_card(ui, cx, state, room));
            }
        } else {
            widgets::card(ui, |ui| approvals(ui, cx, state));
            widgets::card(ui, |ui| people(ui, cx));
        }
    });
}

fn invite_card(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, room: &RoomView) {
    widgets::card_heading(
        ui,
        "Invite people",
        "The code is the key to your room. Share it only with people you want to work with.",
    );
    let Some(code) = room.code.as_ref().map(RoomCode::reveal) else {
        return;
    };
    let p = Palette::of(ui);
    egui::Frame::new()
        .fill(p.field)
        .corner_radius(8)
        // Capitals and digits have nothing below the line, so less space goes there.
        .inner_margin(egui::Margin {
            left: 12,
            right: 12,
            top: 14,
            bottom: 6,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                let size = (ui.available_width() / 9.5).clamp(18.0, 34.0);
                let text = egui::RichText::new(&code).font(egui::FontId::monospace(size));
                ui.add(Label::new(text.color(p.text)).extend());
            });
        });
    widgets::row(ui, |ui| {
        if ui
            .add(Btn::new("Copy code").icon(Icon::Copy).primary())
            .clicked()
        {
            cx.copy(ui, "Room code", code.clone());
        }
        if let Some(invite) = &room.invite
            && ui
                .add(Btn::new("Copy invite").icon(Icon::Copy))
                .on_hover_text("The invite holds the code and your address in one text.")
                .clicked()
        {
            cx.copy(ui, "Invite", invite.clone());
        }
    });
    ui.add_space(S1);
    ui.horizontal_top(|ui| {
        if let Some(texture) = room.invite.as_ref().and_then(|text| qr(ui, state, text)) {
            ui.add(
                egui::Image::new(&texture)
                    .fit_to_exact_size(Vec2::splat(156.0))
                    .alt_text("QR code with the invite"),
            );
            ui.add_space(S2);
        }
        ui.vertical(|ui| {
            ui.label(theme::bold("Or scan the invite"));
            widgets::muted_small(
                ui,
                "The QR code holds the same text as Copy invite. Hide it when you stream or share your screen.",
            );
            ui.add_space(S1);
            ui.label(theme::small("Your address").color(p.text));
            for addr in room.addrs.iter().take(4) {
                widgets::cut(ui, theme::mono(addr.to_string()).color(p.muted));
            }
        });
    });
}

/// Black on white with the empty border that scanners need, on every theme.
fn qr(ui: &Ui, state: &mut State, text: &str) -> Option<TextureHandle> {
    if let Some(qr) = state.qr.as_ref().filter(|qr| qr.text == text) {
        return Some(qr.texture.clone());
    }
    const BORDER: usize = 4;
    let code = qrcode::QrCode::new(text).ok()?;
    let width = code.width();
    let side = width + 2 * BORDER;
    let mut pixels = vec![Color32::WHITE; side * side];
    for (index, module) in code.to_colors().into_iter().enumerate() {
        let (x, y) = (index % width + BORDER, index / width + BORDER);
        if module == qrcode::Color::Dark
            && let Some(pixel) = pixels.get_mut(y * side + x)
        {
            *pixel = Color32::BLACK;
        }
    }
    let image = ColorImage::new([side, side], pixels);
    let texture = ui.load_texture("invite-qr", image, TextureOptions::NEAREST);
    state.qr = Some(Qr {
        text: text.to_owned(),
        texture: texture.clone(),
    });
    Some(texture)
}

fn approvals(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    widgets::card_heading(ui, "Waiting for your approval", "");
    if cx.snap.pending.is_empty() {
        widgets::empty(
            ui,
            Icon::CheckCircle,
            "Nobody is waiting",
            "People who enter the right code show up here. They see nothing until you approve them.",
        );
        return;
    }
    let default_role = cx.snap.config.default_role;
    for (index, person) in cx.snap.pending.iter().enumerate() {
        if index > 0 {
            ui.separator();
        }
        let answer = state
            .answers
            .entry(person.device)
            .or_insert((default_role, false));
        let settled = settled(ui, &mut state.places, person.device, index);
        ui.push_id(person.device, |ui| {
            approval(ui, cx.out, person, answer, settled);
        });
    }
}

/// `false` just after a card appeared or moved. Its buttons do nothing then, so a click that
/// was meant for somebody else cannot let the wrong person in.
fn settled(
    ui: &Ui,
    places: &mut HashMap<DeviceId, (usize, f64)>,
    device: DeviceId,
    index: usize,
) -> bool {
    const PAUSE: f64 = 0.8;
    let now = ui.input(|i| i.time);
    let place = places.entry(device).or_insert((index, now));
    if place.0 != index {
        *place = (index, now);
    }
    let left = PAUSE - (now - place.1);
    if left > 0.0 {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(left));
    }
    left <= 0.0
}

fn approval(
    ui: &mut Ui,
    out: &mut Vec<AppCommand>,
    person: &PendingView,
    (role, remember): &mut (Role, bool),
    settled: bool,
) {
    let p = Palette::of(ui);
    widgets::sides(
        ui,
        |ui| {
            let name = safe(&person.name);
            widgets::person_tag(ui, &name, p.muted, 34.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                widgets::cut(ui, theme::bold(name));
                let device = format!("Device {} at {}", person.device.code(), person.addr.ip());
                widgets::cut(ui, theme::small(device).color(p.muted));
            });
        },
        |ui| {
            if person.trusted {
                widgets::chip(ui, Some(Icon::CheckCircle), "Known device", p.ok)
                    .on_hover_text("You remembered this device in an earlier session.");
            } else {
                widgets::chip(ui, Some(Icon::Question), "New device", p.warn).on_hover_text(
                    "Names can be faked. If you are unsure, ask the person to read out the device number on their screen.",
                );
            }
        },
    );
    if person.name_in_use {
        widgets::row(ui, |ui| {
            widgets::icon(ui, Icon::Warning, 18.0, p.warn);
            ui.label(
                theme::small(
                    "Somebody you know already uses this name. Compare the device number.",
                )
                .color(p.warn),
            );
        });
    }
    widgets::field(ui, "Role", role_meaning(*role), None, |ui| {
        role_picker(ui, "role", role, 150.0)
    });
    widgets::switch(ui, remember, "Remember this device").on_hover_text(
        "Next time this device gets in without asking you. It still needs the room code.",
    );
    ui.add_space(S1);
    widgets::row(ui, |ui| {
        if ui
            .add_enabled(settled, Btn::new("Approve").icon(Icon::Check).primary())
            .clicked()
        {
            out.push(AppCommand::Approve {
                device: person.device,
                role: *role,
                remember: *remember,
            });
        }
        if ui
            .add_enabled(settled, Btn::new("Deny").icon(Icon::Cross))
            .clicked()
        {
            out.push(AppCommand::Deny {
                device: person.device,
            });
        }
    });
}

pub fn role_picker(ui: &mut Ui, id: &str, role: &mut Role, width: f32) -> egui::Response {
    ComboBox::from_id_salt(id)
        .selected_text(role.label())
        .width(width)
        .show_ui(ui, |ui| {
            for choice in GUEST_ROLES {
                ui.selectable_value(role, choice, choice.label())
                    .on_hover_text(role_meaning(choice));
            }
        })
        .response
}

// ---- everybody -------------------------------------------------------------

fn people(ui: &mut Ui, cx: &mut Cx<'_>) {
    let p = Palette::of(ui);
    widgets::sides(
        ui,
        |ui| {
            ui.label(theme::card_title("In the room"));
        },
        |ui| {
            if ui.add(Btn::new("Manage").quiet().small()).clicked() {
                *cx.go = Screen::Live;
            }
        },
    );
    for peer in &cx.snap.peers {
        widgets::sides(
            ui,
            |ui| {
                let name = safe(&peer.name);
                widgets::person_tag(ui, &name, theme::peer_colour(peer.color), 26.0);
                widgets::cut(ui, name);
            },
            |ui| {
                ui.label(theme::small(peer.role.label()).color(p.muted));
                if peer.is_me {
                    ui.label(theme::small("You").color(p.muted));
                }
            },
        );
    }
}

fn joined(ui: &mut Ui, cx: &mut Cx<'_>) {
    heading(ui, "You are in", "", |ui| {
        leave_button(
            ui,
            cx,
            "Leave room",
            "Leave the room?",
            "Files that are still being received will stop. You can join again with the code.",
        );
    });
    if cx.snap.phase == Phase::Reconnecting {
        widgets::banner(
            ui,
            Severity::Warning,
            "The connection to the host was lost. MixerLink keeps trying. Your project is untouched.",
            |_| {},
        );
    }
    widgets::grid(ui, 380.0, 2, |ui, index| {
        widgets::card(ui, |ui| {
            if index == 0 {
                next_steps(ui, cx);
            } else {
                people(ui, cx);
            }
        });
    });
}

fn next_steps(ui: &mut Ui, cx: &mut Cx<'_>) {
    widgets::card_heading(ui, "Good things to do first", "");
    let steps = [
        (
            Screen::Matrix,
            "Compare your setups",
            "See which plugins or versions differ before you exchange projects.",
        ),
        (
            Screen::Files,
            "Get the current project",
            "Live edits only make sense when everyone has the same project open.",
        ),
        (
            Screen::Live,
            "Watch the live session",
            "See who changes what, and lock what you want to keep to yourself.",
        ),
    ];
    for (screen, title, text) in steps {
        widgets::sides(
            ui,
            |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(Label::new(theme::bold(title)).wrap());
                    widgets::muted_small(ui, text);
                });
            },
            |ui| {
                ui.push_id(title, |ui| {
                    if ui.add(Btn::new("Open")).clicked() {
                        *cx.go = screen;
                    }
                });
            },
        );
        ui.add_space(S3 - S2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let show = |t: &str| parse_address(t, 47_820).map(|a| a.to_string());
        assert_eq!(
            show(" 192.168.1.20 ").as_deref(),
            Some("192.168.1.20:47820")
        );
        assert_eq!(
            show("192.168.1.20:5000").as_deref(),
            Some("192.168.1.20:5000")
        );
        assert_eq!(show("[fe80::1]:5000").as_deref(), Some("[fe80::1]:5000"));
        assert_eq!(show("fe80::1").as_deref(), Some("[fe80::1]:47820"));
        assert_eq!(show("my-pc"), None);
        assert_eq!(show("1.2.3.4:0"), None);
    }

    #[test]
    fn ports() {
        assert!(port_error("47820").is_none());
        for bad in ["80", "", "70000", "abc", "-1"] {
            assert!(port_error(bad).is_some(), "{bad}");
        }
    }
}
