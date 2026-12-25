//! Offering, receiving and backing up files.

use crate::app::{Confirm, Cx, Screen, heading};
use crate::dialogs::Purpose;
use crate::icons::Icon;
use crate::theme::{self, Palette, S1, S2};
use crate::widgets::{self, Btn, safe};
use crate::{brand, motion};
use egui::{Label, Ui};
use mixerlink_app::api::{AppCommand, BackupView, OfferView, Phase, TransferState};
use mixerlink_proto::control::OfferKind;
use mixerlink_proto::limits::MAX_NOTE;

#[derive(Debug, Default)]
pub struct State {
    note: String,
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    heading(
        ui,
        "Files",
        "Nothing is downloaded or overwritten until you click.",
        |_| {},
    );
    let in_room = cx.snap.phase.in_room();
    let may_offer = in_room && cx.snap.my_role.is_some_and(|r| r.may_offer_files());
    widgets::card(ui, |ui| {
        widgets::card_heading(
            ui,
            "Share",
            "People see the name and size. The file is sent only to those who accept it.",
        );
        if may_offer {
            share(ui, cx, state);
        } else if in_room {
            widgets::muted(
                ui,
                "Your role does not allow offering files. Ask the host to make you Co-op.",
            );
        } else {
            widgets::muted(ui, "Join a room to share files.");
            if ui.add(Btn::new("Go to Home")).clicked() {
                *cx.go = Screen::Home;
            }
        }
    });
    offer_list(ui, cx, false);
    offer_list(ui, cx, true);
    backups(ui, cx);
}

fn share(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    widgets::field(ui, "Note for the project (optional)", "", None, |ui| {
        widgets::text_box(
            ui,
            &mut state.note,
            "What changed in this version?",
            MAX_NOTE,
        )
    });
    let free = !cx.dialogs.is_open();
    widgets::row(ui, |ui| {
        let project = Btn::new("Offer a project").icon(Icon::Project).primary();
        if ui
            .add_enabled(free, project)
            .on_hover_text("Choose a saved FL Studio project (.flp).")
            .clicked()
        {
            let note = std::mem::take(&mut state.note);
            cx.dialogs.open(ui.ctx(), Purpose::OfferProject { note });
        }
        if ui
            .add_enabled(free, Btn::new("Offer samples").icon(Icon::Sample))
            .on_hover_text("Choose one or more audio files.")
            .clicked()
        {
            cx.dialogs.open(ui.ctx(), Purpose::OfferSamples);
        }
    });
}

/// Diameter of the ring in front of a file.
const RING: f32 = 42.0;

fn offer_list(ui: &mut Ui, cx: &mut Cx<'_>, mine: bool) {
    let snap = cx.snap;
    // Requests that need an answer first, then the newest.
    let mut offers: Vec<&OfferView> = snap.offers.iter().filter(|o| o.mine == mine).collect();
    offers.sort_by_key(|o| {
        let group = match o.state {
            TransferState::Active { .. } => 0,
            TransferState::Offered => 1,
            TransferState::Failed(_) => 2,
            TransferState::Finished { .. } => 3,
            TransferState::Declined | TransferState::Withdrawn => 4,
        };
        (
            group,
            !o.requested_by_host,
            u64::MAX - o.offer.created_unix_ms,
        )
    });
    widgets::card(ui, |ui| {
        let title = if mine {
            "Offered by you"
        } else {
            "Offered to you"
        };
        widgets::card_heading(ui, title, "");
        if offers.is_empty() {
            let (title, text) = if mine {
                (
                    "You have not offered anything",
                    "Use Share above to offer a project or samples.",
                )
            } else {
                (
                    "Nothing here yet",
                    "Projects and samples from others show up here.",
                )
            };
            widgets::empty(ui, Icon::Folder, title, text);
        }
        for (index, offer) in offers.into_iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            ui.push_id(offer.offer.id, |ui| offer_row(ui, cx, offer));
        }
    });
}

fn offer_row(ui: &mut Ui, cx: &mut Cx<'_>, view: &OfferView) {
    let p = Palette::of(ui);
    let seen = motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
    ui.multiply_opacity(seen);
    let offer = &view.offer;
    let owner = if view.mine {
        "You".to_owned()
    } else {
        cx.snap
            .peers
            .iter()
            .find(|peer| peer.id == offer.owner)
            .map_or_else(|| "Someone who left".to_owned(), |peer| safe(&peer.name))
    };
    let when = widgets::ago(cx.now_ms, offer.created_unix_ms);
    let (icon, kind) = match offer.kind {
        OfferKind::Checkpoint => (Icon::Project, "Project"),
        OfferKind::Sample => (Icon::Sample, "Sample"),
    };
    widgets::sides(
        ui,
        |ui| {
            let ring = match view.state {
                TransferState::Active { .. } => p.accent,
                TransferState::Finished { .. } => p.ok,
                TransferState::Failed(_) => p.bad,
                _ => brand::quiet_track(&p),
            };
            widgets::ringed(ui, icon, RING, ring, p.text);
            ui.add_space(S1);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                widgets::cut(ui, theme::bold(safe(offer.path.file_name())))
                    .on_hover_text(safe(offer.path.as_str()));
                let size = widgets::file_size(offer.size);
                let line = format!("{owner}, {when}. {kind}, {size}");
                widgets::cut(ui, theme::small(line).color(p.muted));
            });
        },
        |ui| actions(ui, cx, view),
    );
    // The details line up with the name, right of the ring.
    ui.spacing_mut().indent = RING + S2 + S1;
    ui.visuals_mut().indent_has_left_vline = false;
    ui.indent("details", |ui| {
        ui.spacing_mut().item_spacing.y = S1;
        ui.spacing_mut().interact_size.y = 20.0;
        if view.requested_by_host && !view.mine {
            ui.horizontal(|ui| {
                widgets::icon(ui, Icon::Info, 15.0, p.info);
                let text = if cx.snap.phase == Phase::Hosting {
                    "You asked everyone to get this version."
                } else {
                    "The host asks everyone to get this version."
                };
                ui.label(theme::small(text));
            });
        }
        if !offer.note.is_empty() {
            ui.add(Label::new(theme::small(format!("“{}”", safe(&offer.note)))).wrap());
        }
        ui.horizontal_wrapped(|ui| {
            widgets::explained(
                ui,
                &format!("Fingerprint {}", offer.hash.short()),
                "A short number computed from the content (BLAKE3). MixerLink checks the full one after the transfer, so a damaged or swapped file is never saved.",
            );
            if let Some(version) = &offer.fl_version {
                widgets::muted_small(ui, format!("Saved in FL Studio {}", safe(version)));
            }
        });
        progress(ui, view);
    });
}

fn progress(ui: &mut Ui, view: &OfferView) {
    let p = Palette::of(ui);
    match &view.state {
        TransferState::Active { done, total } => {
            #[allow(clippy::cast_precision_loss)]
            let part = *done as f32 / (*total).max(1) as f32;
            let text = format!(
                "{} of {}",
                widgets::file_size(*done),
                widgets::file_size(*total)
            );
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 150.0).clamp(80.0, 420.0);
                widgets::progress_bar(ui, ui.scope_id().with("bar"), part, width);
                widgets::cut(ui, theme::small(text).color(p.muted));
            });
        }
        TransferState::Finished { path } => {
            let folder = path.parent().unwrap_or(path).display().to_string();
            let response = widgets::cut(
                ui,
                theme::small(format!("Saved in {folder}")).color(p.muted),
            );
            response.on_hover_text(path.display().to_string());
        }
        TransferState::Failed(reason) => {
            ui.add(Label::new(theme::small(safe(reason)).color(p.bad)).wrap());
        }
        TransferState::Offered | TransferState::Declined | TransferState::Withdrawn => {}
    }
}

/// Laid out from right to left.
fn actions(ui: &mut Ui, cx: &mut Cx<'_>, view: &OfferView) {
    let p = Palette::of(ui);
    let id = view.offer.id;
    let is_host = cx.snap.phase == Phase::Hosting;
    match &view.state {
        TransferState::Offered if view.mine => {
            if ui.add(Btn::new("Withdraw").quiet()).clicked() {
                cx.send(AppCommand::WithdrawOffer(id));
            }
            if is_host && view.offer.kind == OfferKind::Checkpoint {
                if view.requested_by_host {
                    widgets::chip(ui, Some(Icon::Check), "Everyone was asked", p.ok);
                } else if ui
                    .add(Btn::new("Ask everyone to get it").icon(Icon::People))
                    .on_hover_text("Shows a request. Each person still decides for themselves.")
                    .clicked()
                {
                    cx.send(AppCommand::AskEveryoneToPull(id));
                }
            }
        }
        TransferState::Offered => {
            if ui.add(Btn::new("Decline").quiet()).clicked() {
                cx.send(AppCommand::DeclineOffer(id));
            }
            accept(ui, cx, view, "Accept");
        }
        TransferState::Declined => {
            accept(ui, cx, view, "Accept after all");
            widgets::chip(ui, Some(Icon::Cross), "Declined", p.muted);
        }
        TransferState::Active { .. } => {
            if ui.add(Btn::new("Cancel").icon(Icon::Cross)).clicked() {
                cx.send(AppCommand::CancelTransfer(id));
            }
        }
        TransferState::Finished { .. } => {
            widgets::chip(ui, Some(Icon::CheckCircle), "Received and checked", p.ok);
        }
        TransferState::Failed(_) => {
            if !view.mine {
                accept(ui, cx, view, "Try again");
            }
            widgets::chip(ui, Some(Icon::Problem), "Failed", p.bad);
        }
        TransferState::Withdrawn => {
            widgets::chip(ui, Some(Icon::Blocked), "Withdrawn", p.muted);
        }
    }
}

fn accept(ui: &mut Ui, cx: &mut Cx<'_>, view: &OfferView, label: &str) {
    let folder = cx.snap.config.asset_dir.as_ref().map_or_else(
        || r"Documents\MixerLink".to_owned(),
        |f| f.display().to_string(),
    );
    if ui
        .add_enabled(
            !cx.dialogs.is_open(),
            Btn::new("Choose another folder")
                .icon(Icon::Folder)
                .icon_only(),
        )
        .clicked()
    {
        cx.dialogs
            .open(ui.ctx(), Purpose::AcceptInto(view.offer.id));
    }
    if ui
        .add(Btn::new(label).icon(Icon::Download).primary())
        .on_hover_text(format!(
            "Saves a new file in {folder}. Existing files are never replaced."
        ))
        .clicked()
    {
        cx.send(AppCommand::AcceptOffer {
            offer: view.offer.id,
            folder: None,
        });
    }
}

fn backups(ui: &mut Ui, cx: &mut Cx<'_>) {
    widgets::card(ui, |ui| {
        widgets::card_heading(
            ui,
            "Backups",
            "Copies MixerLink made on this PC before something changed.",
        );
        if cx.snap.backups.is_empty() {
            widgets::empty(
                ui,
                Icon::Clock,
                "No backups yet",
                "MixerLink makes one by itself before it changes a file.",
            );
        }
        for (index, backup) in cx.snap.backups.iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            ui.push_id(&backup.id, |ui| backup_row(ui, cx, backup));
        }
    });
}

fn backup_row(ui: &mut Ui, cx: &mut Cx<'_>, backup: &BackupView) {
    let p = Palette::of(ui);
    let seen = motion::appear(ui.ctx(), ui.scope_id().with("seen"), motion::MOVE);
    ui.multiply_opacity(seen);
    let when = widgets::ago(cx.now_ms, backup.created_unix_ms);
    widgets::sides(
        ui,
        |ui| {
            widgets::ringed(ui, Icon::Clock, RING, brand::quiet_track(&p), p.text);
            ui.add_space(S1);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                widgets::cut(ui, theme::bold(safe(&backup.original_name)));
                let line = format!("{when}, {}", widgets::file_size(backup.size));
                widgets::cut(ui, theme::small(line).color(p.muted));
            });
        },
        |ui| {
            let delete = Btn::new("Delete backup")
                .icon(Icon::Trash)
                .icon_only()
                .quiet();
            if ui.add(delete).clicked() {
                *cx.confirm = Some(Confirm {
                    title: "Delete this backup?".into(),
                    body: format!("The copy of {} is removed for good.", backup.original_name),
                    action: "Delete",
                    command: AppCommand::DeleteBackup {
                        id: backup.id.clone(),
                    },
                });
            }
            if ui
                .add_enabled(
                    !cx.dialogs.is_open(),
                    Btn::new("Restore a copy").icon(Icon::Undo),
                )
                .on_hover_text("You choose where the copy goes. The backup itself stays.")
                .clicked()
            {
                cx.dialogs.open(
                    ui.ctx(),
                    Purpose::RestoreBackup {
                        id: backup.id.clone(),
                        name: safe(&backup.original_name),
                    },
                );
            }
        },
    );
}
