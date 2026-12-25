//! Creating and joining rooms, and letting people in.

use crate::app::{Confirm, Cx, Screen, heading, phase_text, role_meaning};
use crate::brand;
use crate::icons::Icon;
use crate::motion;
use crate::screens::live::{NewRows, status_line};
use crate::screens::overview::{self, Part, main_and_side};
use crate::theme::{self, Palette, S1, S2, S3, S4};
use crate::widgets::{self, Btn, safe};
use egui::{Color32, ColorImage, Label, RichText, TextureHandle, TextureOptions, Ui, Vec2};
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

struct Joining {
    room: RoomId,
    code: String,
    /// False while the form folds away.
    open: bool,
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
    joining: Option<Joining>,
    answers: HashMap<DeviceId, (Role, bool)>,
    /// Place of each waiting person in the list, and since when.
    places: HashMap<DeviceId, (usize, f64)>,
    qr: Option<Qr>,
    rows: NewRows,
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
        Phase::Joined | Phase::Reconnecting => joined(ui, cx, state),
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
    ui.add_space(S1);
    let wide = is_wide(ui);
    let count = if wide { 3 } else { 2 };
    widgets::card_grid(ui, "start", 340.0, count, |ui, index| match index {
        0 => create_form(ui, cx, state),
        1 => join_form(ui, cx, state),
        _ => found_rooms(ui, cx, state),
    });
    if wide {
        main_and_side(ui, "before", 300.0, |ui, part, height| {
            if part == Part::Main {
                return overview::how_it_works(ui, height);
            }
            if cx.snap.demo {
                return overview::ready(ui, cx, height);
            }
            // The offer stands at the bottom, as high as it was in the last frame.
            let id = ui.scope_id().with("offer");
            let offer = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(90.0);
            let ready = overview::ready(ui, cx, height - offer);
            let top = ui.cursor().top();
            explore_demo(ui, cx);
            let used = ui.cursor().top() - top;
            ui.data_mut(|d| d.insert_temp(id, used));
            ready + used
        });
        return;
    }
    main_and_side(ui, "rooms", 200.0, |ui, part, height| {
        if part == Part::Side {
            return overview::ready(ui, cx, height);
        }
        let top = ui.cursor().top();
        let fill = Palette::of(ui).card;
        let natural = widgets::card_down_to(ui, top + height, fill, |ui, _| {
            found_rooms(ui, cx, state);
            0.0
        });
        natural - top
    });
    overview::how_it_works(ui, 0.0);
    if !cx.snap.demo {
        explore_demo(ui, cx);
    }
}

/// Room for three columns of cards.
fn is_wide(ui: &Ui) -> bool {
    ui.available_width() >= 1240.0
}

fn explore_demo(ui: &mut Ui, cx: &mut Cx<'_>) {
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
    let port_problem = port_error(port);
    let advanced = state.advanced || port_problem.is_some();
    if widgets::hanging(ui, Btn::new("Advanced").chevron(advanced)).clicked() {
        state.advanced = !state.advanced;
    }
    motion::reveal(ui, "advanced", advanced, |ui| {
        widgets::field(
            ui,
            "Network port (UDP)",
            "Change this only if another program already uses it.",
            port_problem,
            |ui| widgets::number_box(ui, port, "47820", 5),
        );
    });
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
    let ways = ["Invite", "Code and address"];
    if let Some(way) = widgets::segments(ui, "way", &ways, usize::from(state.by_address)) {
        state.by_address = way == 1;
    }
    ui.scope(|ui| {
        let id = ui.scope_id().with(("way", state.by_address));
        ui.multiply_opacity(motion::appear(ui.ctx(), id, motion::MOVE));
        join_fields(ui, cx, state);
    });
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
            if widgets::hanging_right(ui, Btn::new("Change name")).clicked() {
                *cx.go = Screen::Settings;
            }
        },
    );
}

fn join_fields(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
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
    // A room that was just found fades in.
    let seen = motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
    ui.multiply_opacity(seen);
    widgets::sides(
        ui,
        |ui| {
            widgets::icon(ui, Icon::People, 22.0, p.accent);
            ui.add_space(S1);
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
                state.joining = Some(Joining {
                    room: room.id,
                    code: String::new(),
                    open: true,
                });
            }
        },
    );
    let here = state.joining.as_mut().filter(|j| j.room == room.id);
    let open = here.as_ref().is_some_and(|j| j.open);
    let shown = motion::reveal(ui, "code", open, |ui| {
        if let Some(joining) = here {
            code_form(ui, out, joining);
        }
    });
    let folded = shown.is_none() && !open;
    if folded && state.joining.as_ref().is_some_and(|j| j.room == room.id) {
        state.joining = None;
    }
}

fn code_form(ui: &mut Ui, out: &mut Vec<AppCommand>, joining: &mut Joining) {
    let code = &mut joining.code;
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
            // Taken out, not copied: the form still folds away and must not keep the code.
            let code = std::mem::take(code);
            out.push(AppCommand::JoinDiscovered {
                room: joining.room,
                code: code.trim().to_owned(),
            });
            joining.open = false;
        }
        if ui.add(Btn::new("Cancel").quiet()).clicked() {
            joining.open = false;
        }
    });
    ui.add_space(S1);
}

fn progress(ui: &mut Ui, cx: &mut Cx<'_>) {
    // The two rings of the logo come closer with every step towards the room.
    let (apart, detail) = match cx.snap.phase {
        Phase::WaitingForApproval => (
            0.45,
            "The room code was right. The host now decides whether to let you in.",
        ),
        Phase::Connecting => (1.0, "Looking for the host and checking the room code."),
        _ => (1.0, "Preparing an encrypted room on this PC."),
    };
    let apart = motion::glide(ui.ctx(), ui.scope_id().with("apart"), apart, motion::TURN);
    ui.add_space((ui.ctx().content_rect().height() * 0.12).min(110.0));
    ui.vertical_centered(|ui| {
        ui.set_max_width(440.0);
        brand::waiting(ui, 108.0, apart);
        ui.add_space(S4);
        ui.add(Label::new(theme::page_title(phase_text(cx.snap.phase))).wrap());
        widgets::muted(ui, detail);
        if let (Phase::WaitingForApproval, Some(me)) = (cx.snap.phase, cx.snap.my_device) {
            widgets::muted(ui, format!("Your device number: {}", me.code()));
        }
        ui.add_space(S3);
        if ui.add(Btn::new("Cancel").icon(Icon::Cross)).clicked() {
            cx.send(AppCommand::LeaveRoom);
        }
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
    ui.add_space(S1);
    let p = Palette::of(ui);
    let code_card = if p.outlined() { p.card } else { p.accent_fill };
    let wide = is_wide(ui);
    let count = if wide { 3 } else { 2 };
    widgets::level(ui, "hosting", 380.0, count, |ui, index, bottom| {
        if index == 0 {
            return widgets::card_down_to(ui, bottom, code_card, |ui, end| match &cx.snap.room {
                Some(room) => invite(ui, cx, state, room, end),
                None => 0.0,
            });
        }
        if index == 2 {
            return people_card(ui, cx, true, bottom);
        }
        if wide {
            return widgets::card_down_to(ui, bottom, p.card, |ui, _| {
                approvals(ui, cx, state);
                0.0
            });
        }
        widgets::card(ui, |ui| approvals(ui, cx, state));
        people_card(ui, cx, false, bottom)
    });
    main_and_side(ui, "session", 260.0, |ui, part, height| match part {
        Part::Main => overview::activity(ui, cx, &mut state.rows, height),
        Part::Side => overview::glance(ui, cx, height),
    });
}

fn people_card(ui: &mut Ui, cx: &mut Cx<'_>, detailed: bool, bottom: f32) -> f32 {
    let fill = Palette::of(ui).card;
    widgets::card_down_to(ui, bottom, fill, |ui, _| {
        people(ui, cx, detailed);
        0.0
    })
}

/// The room code is what a host came for, so it stands on the orange of the logo.
/// The QR code grows down to `end`. Returns how much it grew.
fn invite(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, room: &RoomView, end: f32) -> f32 {
    let p = Palette::of(ui);
    let ink = if p.outlined() { p.text } else { p.on_accent };
    ui.visuals_mut().override_text_color = Some(ink);
    ui.label(theme::card_title("Invite people"));
    ui.add(
        Label::new(
            "The code is the key to your room. Share it only with people you want to work with.",
        )
        .wrap(),
    );
    let Some(code) = room.code.as_ref().map(RoomCode::reveal) else {
        return 0.0;
    };
    ui.add_space(S2);
    let size = (ui.available_width() / 9.6).clamp(18.0, 52.0);
    let text = RichText::new(&code)
        .font(theme::strong(size))
        .extra_letter_spacing(size * 0.05);
    ui.add(Label::new(text).extend());
    ui.add_space(S2);
    widgets::row(ui, |ui| {
        let copy = Btn::new("Copy code").icon(Icon::Copy).primary();
        if ui.add(copy.on_orange().confirms()).clicked() {
            cx.copy(ui, "Room code", code.clone());
        }
        if let Some(invite) = &room.invite
            && ui
                .add(
                    Btn::new("Copy invite")
                        .icon(Icon::Copy)
                        .on_orange()
                        .confirms(),
                )
                .on_hover_text("The invite holds the code and your address in one text.")
                .clicked()
        {
            cx.copy(ui, "Invite", invite.clone());
        }
    });
    ui.add_space(S4);
    // The bigger, the easier a phone reads it. The words beside it need some space too.
    let width = ui.available_width();
    let smallest = (width * 0.3).clamp(130.0, 156.0);
    let most = (width - 180.0).clamp(smallest, 300.0);
    let side = (end - ui.cursor().top()).clamp(smallest, most);
    ui.horizontal_top(|ui| {
        if let Some(texture) = room.invite.as_ref().and_then(|text| qr(ui, state, text)) {
            ui.add(
                egui::Image::new(&texture)
                    .fit_to_exact_size(Vec2::splat(side))
                    .corner_radius(theme::CARD_RADIUS - 4)
                    .alt_text("QR code with the invite"),
            );
            ui.add_space(S3);
        }
        ui.vertical(|ui| {
            ui.label(theme::bold("Or scan the invite"));
            ui.add(
                Label::new(theme::small(
                    "The QR code holds the same text as Copy invite. Hide it when you stream or share your screen.",
                ))
                .wrap(),
            );
            ui.add_space(S2);
            ui.label(theme::bold("Your address"));
            for addr in room.addrs.iter().take(4) {
                widgets::cut(ui, theme::small(addr.to_string()));
            }
        });
    });
    side - smallest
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
    let seen = motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
    ui.multiply_opacity(seen);
    widgets::sides(
        ui,
        |ui| {
            let name = safe(&person.name);
            widgets::person_tag(ui, &name, p.accent, 40.0);
            ui.add_space(S1);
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
    ui.add_space(S1);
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
    let shown = role.label();
    widgets::dropdown(ui, id, width, shown, |ui| {
        for choice in GUEST_ROLES {
            ui.selectable_value(role, choice, choice.label())
                .on_hover_text(role_meaning(choice));
        }
    })
}

// ---- everybody -------------------------------------------------------------

/// `detailed` also says how everybody is doing, for windows with enough space.
fn people(ui: &mut Ui, cx: &mut Cx<'_>, detailed: bool) {
    let p = Palette::of(ui);
    let size = if detailed { 40.0 } else { 32.0 };
    if widgets::card_heading_with(ui, "In the room", Btn::new("Manage")).clicked() {
        *cx.go = Screen::Live;
    }
    if detailed {
        ui.spacing_mut().item_spacing.y = S3 + 2.0;
    }
    for peer in &cx.snap.peers {
        ui.push_id(peer.id, |ui| {
            let seen = motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
            ui.multiply_opacity(seen);
            widgets::sides(
                ui,
                |ui| {
                    let name = safe(&peer.name);
                    widgets::person_tag(ui, &name, theme::peer_colour(peer.color), size);
                    ui.add_space(S1);
                    if detailed {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            widgets::cut(ui, theme::bold(name));
                            status_line(ui, peer);
                        });
                    } else {
                        widgets::cut(ui, name);
                    }
                },
                |ui| {
                    ui.label(theme::small(peer.role.label()).color(p.muted));
                    if peer.is_me {
                        ui.label(theme::small("You").color(p.accent));
                    }
                },
            );
        });
    }
}

fn joined(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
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
    ui.add_space(S1);
    next_steps(ui, cx);
    let wide = is_wide(ui);
    main_and_side(ui, "session", 260.0, |ui, part, height| {
        if part == Part::Main {
            return overview::activity(ui, cx, &mut state.rows, height);
        }
        let top = ui.cursor().top();
        people_card(ui, cx, wide, top);
        let used = ui.cursor().top() - top;
        used + overview::glance(ui, cx, height - used)
    });
}

fn next_steps(ui: &mut Ui, cx: &mut Cx<'_>) {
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
    ui.label(theme::card_title("Good things to do first"));
    widgets::card_grid(ui, "first", 250.0, steps.len(), |ui, index| {
        let Some((screen, title, text)) = steps.get(index) else {
            return;
        };
        ui.add(Label::new(theme::bold(format!("{}. {title}", index + 1))).wrap());
        widgets::muted_small(ui, *text);
        ui.add_space(S1);
        if ui.add(Btn::new("Open").icon(screen.icon())).clicked() {
            *cx.go = *screen;
        }
    });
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
