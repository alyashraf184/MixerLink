//! Setting up and checking the connection to FL Studio.

use crate::app::{Confirm, Cx, heading};
use crate::dialogs::Purpose;
use crate::icons::{self, Icon};
use crate::theme::{self, Palette, S1, S2, S3, S4};
use crate::widgets::{self, Btn, safe};
use crate::{brand, motion};
use egui::{Color32, Label, Rect, Response, Sense, Stroke, Ui, Vec2, WidgetInfo, pos2, vec2};
use mixerlink_app::api::{AppCommand, BridgeState, HealthCheck, HealthId, HealthState};
use mixerlink_proto::bridge::feature;

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>) {
    heading(
        ui,
        "FL Studio link",
        "MixerLink talks to FL Studio through a small script and two virtual MIDI cables.",
        |ui| {
            if ui
                .add(Btn::new("Check again").icon(Icon::Refresh).spin_once())
                .clicked()
            {
                cx.send(AppCommand::RefreshHealth);
            }
        },
    );
    widgets::grid(ui, 380.0, 2, |ui, index| {
        ui.spacing_mut().item_spacing.y = S3;
        if index == 0 {
            widgets::card(ui, |ui| steps(ui, cx));
        } else {
            widgets::card(ui, |ui| connection(ui, cx));
            widgets::card(ui, |ui| abilities(ui, cx));
            widgets::card(ui, |ui| support(ui, cx));
        }
    });
}

fn steps(ui: &mut Ui, cx: &mut Cx<'_>) {
    ui.spacing_mut().item_spacing.y = S2;
    let done = cx
        .snap
        .health
        .iter()
        .filter(|h| h.state == HealthState::Ok)
        .count();
    let count = cx.snap.health.len();
    let hint = format!("{done} of {count} steps are ready.");
    widgets::sides(
        ui,
        |ui| {
            ui.vertical(|ui| widgets::card_heading(ui, "Setup steps", &hint));
        },
        |ui| {
            #[allow(clippy::cast_precision_loss)]
            let part = done as f32 / count.max(1) as f32;
            ready_knob(ui, part);
        },
    );
    if cx.snap.health.is_empty() {
        widgets::empty(
            ui,
            Icon::Question,
            "Not checked yet",
            "Click Check again to look at FL Studio, the script and the MIDI ports.",
        );
    }
    // The steps are links of one chain: a ring each, joined by a line.
    ui.spacing_mut().item_spacing.y = 0.0;
    for (index, check) in cx.snap.health.iter().enumerate() {
        let last = index + 1 == count;
        let row = ui.push_id(check.id, |ui| {
            step(ui, cx, index + 1, check);
            if !last {
                ui.add_space(S4);
            }
        });
        if !last {
            let p = Palette::of(ui);
            let area = row.response.rect;
            let x = area.left() + MARKER / 2.0;
            brand::round_line(
                ui.painter(),
                pos2(x, area.top() + MARKER + 5.0),
                pos2(x, area.bottom() - 5.0),
                Stroke::new(3.0, brand::quiet_track(&p)),
            );
        }
    }
}

/// How much of the setup is ready, as a knob that turns up.
pub fn ready_knob(ui: &mut Ui, part: f32) {
    let p = Palette::of(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
    let id = ui.scope_id().with("ready");
    let up = motion::appear(ui.ctx(), id.with("up"), motion::TURN);
    let value = motion::glide(ui.ctx(), id, part, motion::TURN) * up;
    let colour = if part >= 1.0 { p.ok } else { p.accent };
    brand::knob(ui.painter(), rect, value, colour, brand::quiet_track(&p));
}

/// Diameter of the ring in front of a step.
const MARKER: f32 = 28.0;

/// A closed ring with a check for what works; everything else keeps its warning sign.
fn marker(ui: &mut Ui, state: HealthState, icon: Icon, colour: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(MARKER), Sense::hover());
    let painter = ui.painter();
    if state == HealthState::Ok {
        painter.circle_stroke(rect.center(), MARKER / 2.0 - 1.5, Stroke::new(3.0, colour));
        let id = response.id.with("check");
        let part = motion::appear(ui.ctx(), id, motion::MOVE);
        icons::paint_check(painter, rect.shrink(8.0), colour, part);
    } else {
        icons::paint(painter, rect.shrink(1.0), icon, colour);
    }
    response
}

fn step(ui: &mut Ui, cx: &mut Cx<'_>, number: usize, check: &HealthCheck) {
    let p = Palette::of(ui);
    let (icon, colour, word) = widgets::health_look(&p, check.state);
    ui.horizontal_top(|ui| {
        marker(ui, check.state, icon, colour).on_hover_text(word);
        ui.add_space(S1);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            // The name stands beside the middle of the ring.
            ui.spacing_mut().interact_size.y = MARKER;
            widgets::sides(
                ui,
                |ui| {
                    widgets::cut(ui, theme::bold(format!("{number}. {}", safe(&check.title))));
                },
                |ui| {
                    ui.label(theme::small(word).color(colour));
                },
            );
            widgets::muted(ui, safe(&check.detail));
            if let Some(fix) = &check.fix {
                ui.add(Label::new(safe(fix)).wrap());
            }
            if check.id == HealthId::FlScript {
                script_buttons(ui, cx, check.state);
            }
        });
    });
}

fn script_buttons(ui: &mut Ui, cx: &mut Cx<'_>, state: HealthState) {
    ui.add_space(S1);
    widgets::row(ui, |ui| {
        let (label, primary) = match state {
            HealthState::Ok => ("Reinstall script", false),
            HealthState::Warning => ("Update script", true),
            HealthState::Failed | HealthState::Unknown => ("Install script", true),
        };
        let button = Btn::new(label).icon(Icon::Download);
        let button = if primary { button.primary() } else { button };
        if ui
            .add(button)
            .on_hover_text("Copies the script into your FL Studio folder. An older version is backed up first.")
            .clicked()
        {
            cx.send(AppCommand::InstallScript);
        }
        let installed = matches!(state, HealthState::Ok | HealthState::Warning);
        if installed && ui.add(Btn::new("Uninstall").quiet()).clicked() {
            *cx.confirm = Some(Confirm {
                title: "Uninstall the script?".into(),
                body: "Live sync stops working until you install it again. Your projects are not touched."
                    .into(),
                action: "Uninstall",
                command: AppCommand::UninstallScript,
            });
        }
    });
}

fn connection(ui: &mut Ui, cx: &mut Cx<'_>) {
    ui.spacing_mut().item_spacing.y = S2;
    let p = Palette::of(ui);
    let bridge = &cx.snap.bridge;
    widgets::card_heading(ui, "Connection", "");
    let (icon, colour, text) = match bridge.state {
        BridgeState::Connected => (Icon::CheckCircle, p.ok, "Connected to FL Studio"),
        BridgeState::WaitingForScript => (Icon::Clock, p.warn, "Waiting for FL Studio to answer"),
        BridgeState::PortsBusy => (Icon::Problem, p.bad, "Another program uses the MIDI ports"),
        BridgeState::PortsMissing => (Icon::Problem, p.bad, "The virtual MIDI ports are missing"),
    };
    ui.horizontal(|ui| {
        widgets::icon(ui, icon, 18.0, colour);
        widgets::cut(ui, theme::bold(text));
    });
    let version = |value: Option<String>| value.unwrap_or_else(|| "Unknown".to_owned());
    let caps = bridge.capabilities.as_ref();
    let answer = match bridge.last_ping_ms {
        Some(ms) => format!("{ms:.1} ms"),
        None => "Not measured".to_owned(),
    };
    let lines = [
        (
            "Answer time",
            answer,
            "How long FL Studio takes to answer. Below 20 ms is good.",
        ),
        (
            "FL Studio version",
            version(caps.map(|c| safe(&c.fl_version))),
            "",
        ),
        (
            "Script version",
            version(caps.map(|c| safe(&c.script_version))),
            "",
        ),
        (
            "Messages received",
            bridge.frames_in.to_string(),
            "Small MIDI messages from FL Studio since MixerLink started.",
        ),
        (
            "Messages sent",
            bridge.frames_out.to_string(),
            "Small MIDI messages to FL Studio since MixerLink started.",
        ),
        (
            "Ignored messages",
            bridge.frames_bad.to_string(),
            "Damaged messages, or messages from another program. A few are normal.",
        ),
    ];
    for (name, value, help) in lines {
        widgets::line(
            ui,
            |ui| {
                if help.is_empty() {
                    ui.label(theme::small(name).color(p.muted));
                } else {
                    widgets::explained(ui, name, help);
                }
            },
            |ui| {
                widgets::cut(ui, theme::mono(value));
            },
        );
    }
    widgets::row(ui, |ui| {
        let connected = bridge.state == BridgeState::Connected;
        if ui
            .add_enabled(connected, Btn::new("Test answer time").icon(Icon::Activity))
            .on_disabled_hover_text("FL Studio is not connected.")
            .clicked()
        {
            cx.send(AppCommand::PingBridge);
        }
        if ui
            .add(Btn::new("Reconnect").icon(Icon::Refresh).spin_once())
            .clicked()
        {
            cx.send(AppCommand::ReconnectBridge);
        }
    });
}

fn abilities(ui: &mut Ui, cx: &Cx<'_>) {
    widgets::card_heading(
        ui,
        "What your FL Studio version supports",
        "Older versions offer less to scripts.",
    );
    let Some(caps) = &cx.snap.bridge.capabilities else {
        widgets::empty(
            ui,
            Icon::Plug,
            "Not known yet",
            "This list appears when FL Studio is connected.",
        );
        return;
    };
    let names = feature::LABELS;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let columns = ((ui.available_width() / 170.0) as usize).clamp(1, 3);
    let rows = names.len().div_ceil(columns);
    ui.spacing_mut().item_spacing = vec2(S3, 2.0);
    ui.columns(columns, |uis| {
        for (ui, names) in uis.iter_mut().zip(names.chunks(rows)) {
            for (bit, name) in names {
                ability(ui, name, caps.features & bit != 0);
            }
        }
    });
}

fn ability(ui: &mut Ui, name: &str, supported: bool) {
    let p = Palette::of(ui);
    let (icon, mark, colour, help) = if supported {
        (Icon::Check, p.ok, p.text, "Supported")
    } else {
        let help = "Not supported by this FL Studio version";
        (Icon::Cross, p.muted, p.muted, help)
    };
    let size = vec2(ui.available_width(), 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, name));
    let at = pos2(rect.left() + 7.0, rect.center().y);
    let at = Rect::from_center_size(at, Vec2::splat(13.0));
    icons::paint(ui.painter(), at, icon, mark);
    let font = egui::FontId::proportional(theme::SMALL);
    let galley = widgets::one_line(ui, name, font, colour, rect.width() - 22.0);
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter()
        .galley(pos2(rect.left() + 22.0, y), galley, colour);
    response.on_hover_text(help);
}

fn support(ui: &mut Ui, cx: &mut Cx<'_>) {
    widgets::card_heading(
        ui,
        "Support log",
        "A text file for bug reports. It holds no room codes, no names and no full folder paths. Read it before you send it.",
    );
    if ui
        .add_enabled(
            !cx.dialogs.is_open(),
            Btn::new("Save support log").icon(Icon::Download),
        )
        .clicked()
    {
        cx.dialogs.open(ui.ctx(), Purpose::SupportLog);
    }
}
