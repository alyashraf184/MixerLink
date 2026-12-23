//! Setting up and checking the connection to FL Studio.

use crate::app::{Confirm, Cx, heading};
use crate::dialogs::Purpose;
use crate::icons::Icon;
use crate::theme::{self, Palette, S1, S2, S3};
use crate::widgets::{self, Btn, safe};
use egui::{Label, Ui, Vec2};
use mixerlink_app::api::{AppCommand, BridgeState, HealthCheck, HealthId, HealthState};
use mixerlink_proto::bridge::feature;

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>) {
    heading(
        ui,
        "FL Studio link",
        "MixerLink talks to FL Studio through a small script and two virtual MIDI cables.",
        |ui| {
            if ui
                .add(Btn::new("Check again").icon(Icon::Refresh))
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
    let hint = format!("{done} of {} steps are ready.", cx.snap.health.len());
    widgets::card_heading(ui, "Setup steps", &hint);
    if cx.snap.health.is_empty() {
        widgets::empty(
            ui,
            Icon::Question,
            "Not checked yet",
            "Click Check again to look at FL Studio, the script and the MIDI ports.",
        );
    }
    for (index, check) in cx.snap.health.iter().enumerate() {
        if index > 0 {
            ui.separator();
        }
        ui.push_id(check.id, |ui| step(ui, cx, index + 1, check));
    }
}

fn step(ui: &mut Ui, cx: &mut Cx<'_>, number: usize, check: &HealthCheck) {
    let p = Palette::of(ui);
    let (icon, colour, word) = widgets::health_look(&p, check.state);
    ui.horizontal_top(|ui| {
        widgets::icon(ui, icon, 22.0, colour).on_hover_text(word);
        ui.add_space(S1);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = S1;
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
        if ui.add(Btn::new("Reconnect").icon(Icon::Refresh)).clicked() {
            cx.send(AppCommand::ReconnectBridge);
        }
    });
}

fn abilities(ui: &mut Ui, cx: &Cx<'_>) {
    let p = Palette::of(ui);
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
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(6.0);
        for (bit, name) in feature::LABELS {
            if caps.features & bit != 0 {
                widgets::chip(ui, Some(Icon::Check), name, p.text).on_hover_text("Supported");
            } else {
                widgets::chip(ui, Some(Icon::Cross), name, p.muted)
                    .on_hover_text("Not supported by this FL Studio version");
            }
        }
    });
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
