//! All settings, what is shared with others, and remembered devices.

use crate::app::{Confirm, Cx, heading, page};
use crate::dialogs::Purpose;
use crate::icons::Icon;
use crate::motion;
use crate::screens::home::role_picker;
use crate::theme::{self, Palette, S3, S4};
use crate::widgets::{self, Btn, safe};
use egui::{Frame, Margin, Panel, ScrollArea, Slider, Ui};
use mixerlink_app::Config;
use mixerlink_app::api::{AppCommand, KeyboardState};
use mixerlink_proto::control::DisplayName;
use mixerlink_proto::daw::ParamGroup;
use mixerlink_proto::limits::MAX_DISPLAY_NAME;
use mixerlink_proto::manifest::SetupManifest;
use std::path::PathBuf;
use std::sync::Arc;

const SCALES: [u16; 8] = [75, 90, 100, 110, 125, 150, 175, 200];
const MAX_SCAN_DIRS: usize = 32;

/// The form. Numbers stay text while they are edited, so typing is never fought.
#[derive(Debug, Clone, PartialEq)]
struct Draft {
    config: Config,
    name: String,
    port: String,
    sample_rate: String,
    buffer_size: String,
    max_file: String,
    quota: String,
}

impl Draft {
    fn new(config: &Config) -> Self {
        let optional = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
        Self {
            name: config.display_name.to_string(),
            port: config.port.to_string(),
            sample_rate: optional(config.sample_rate),
            buffer_size: optional(config.buffer_size),
            max_file: config.max_file_mib.to_string(),
            quota: config.asset_quota_mib.to_string(),
            config: config.clone(),
        }
    }

    fn name_error(&self) -> Option<&'static str> {
        DisplayName::clean(&self.name)
            .is_empty()
            .then_some("Enter the name others should see.")
    }
    fn port_error(&self) -> Option<&'static str> {
        number(&self.port, 1_024, 65_535)
            .is_none()
            .then_some("Use a number from 1024 to 65535.")
    }
    fn sample_rate_error(&self) -> Option<&'static str> {
        optional_number(&self.sample_rate, 8_000, 384_000)
            .is_none()
            .then_some("Use a number from 8000 to 384000, or leave it empty.")
    }
    fn buffer_error(&self) -> Option<&'static str> {
        optional_number(&self.buffer_size, 1, 65_536)
            .is_none()
            .then_some("Use a number from 1 to 65536, or leave it empty.")
    }
    fn max_file_error(&self) -> Option<&'static str> {
        number(&self.max_file, 1, 4_096)
            .is_none()
            .then_some("Use a number from 1 to 4096.")
    }
    fn quota_error(&self) -> Option<&'static str> {
        number(&self.quota, 1, 4_194_304)
            .is_none()
            .then_some("Use a number from 1 to 4194304.")
    }

    /// The finished settings, or `None` while a field is wrong.
    fn build(&self) -> Option<Config> {
        if self.name_error().is_some() {
            return None;
        }
        let mut config = self.config.clone();
        config.display_name = DisplayName::clean(&self.name);
        config.port = u16::try_from(number(&self.port, 1_024, 65_535)?).ok()?;
        config.sample_rate = optional_number(&self.sample_rate, 8_000, 384_000)?;
        config.buffer_size = optional_number(&self.buffer_size, 1, 65_536)?;
        config.max_file_mib = number(&self.max_file, 1, 4_096)?;
        config.asset_quota_mib = number(&self.quota, 1, 4_194_304)?;
        Some(config)
    }
}

fn number(text: &str, min: u32, max: u32) -> Option<u32> {
    text.trim().parse().ok().filter(|v| (min..=max).contains(v))
}

/// Outer `None` = wrong input, inner `None` = left empty.
fn optional_number(text: &str, min: u32, max: u32) -> Option<Option<u32>> {
    if text.trim().is_empty() {
        Some(None)
    } else {
        number(text, min, max).map(Some)
    }
}

#[derive(Debug, Default)]
pub struct State {
    /// The settings the form started from, and the form.
    form: Option<(Config, Draft)>,
    /// Text of the shared data, kept while the data stays the same.
    shared: Option<(Arc<SetupManifest>, Vec<String>)>,
    show_shared: bool,
}

impl State {
    /// Contrast and size to use right now; unsaved choices are shown as a preview.
    #[must_use]
    pub fn look(&self, saved: &Config) -> (bool, u16) {
        let config = self.form.as_ref().map_or(saved, |(_, draft)| &draft.config);
        (config.high_contrast, config.ui_scale_percent)
    }

    /// Fills in a folder the user picked. False when the answer is not for this screen.
    pub fn take_paths(&mut self, purpose: &Purpose, paths: &[PathBuf]) -> bool {
        let ours = matches!(
            purpose,
            Purpose::ScanFolder | Purpose::FlUserFolder | Purpose::ReceiveFolder
        );
        if let (true, Some((_, draft)), Some(path)) = (ours, &mut self.form, paths.first()) {
            let config = &mut draft.config;
            match purpose {
                Purpose::ScanFolder => {
                    if !config.scan_dirs.contains(path) && config.scan_dirs.len() < MAX_SCAN_DIRS {
                        config.scan_dirs.push(path.clone());
                    }
                }
                Purpose::FlUserFolder => config.fl_user_data_dir = Some(path.clone()),
                _ => config.asset_dir = Some(path.clone()),
            }
        }
        ours
    }
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let saved = &cx.snap.config;
    let changed = |form: &(Config, Draft)| form.1 != Draft::new(&form.0);
    // Follow the engine unless the user is in the middle of an edit.
    let stale = state
        .form
        .as_ref()
        .is_none_or(|form| !changed(form) && form.0 != *saved);
    if stale {
        state.form = Some((saved.clone(), Draft::new(saved)));
    }
    let dirty = state.form.as_ref().is_some_and(changed);
    save_bar(ui, cx, state, dirty);
    page(ui, "settings", |ui| {
        heading(ui, "Settings and privacy", "", |_| {});
        let Some((_, draft)) = &mut state.form else {
            return;
        };
        widgets::grid(ui, 380.0, 2, |ui, index| {
            ui.spacing_mut().item_spacing.y = S3;
            if index == 0 {
                widgets::card(ui, |ui| you(ui, draft));
                widgets::card(ui, |ui| rooms(ui, draft));
                widgets::card(ui, |ui| live_sync(ui, draft));
                widgets::card(ui, |ui| live_notes(ui, cx, draft));
            } else {
                widgets::card(ui, |ui| look(ui, draft));
                widgets::card(ui, |ui| received_files(ui, cx, draft));
                widgets::card(ui, |ui| folders(ui, cx, draft));
            }
        });
        shared_data(ui, cx, state);
        devices(ui, cx);
        banned(ui, cx);
    });
}

/// Slides in at the bottom while something is not saved.
fn save_bar(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State, dirty: bool) {
    let p = Palette::of(ui);
    let finished = state.form.as_ref().and_then(|(_, draft)| draft.build());
    let mut discard = false;
    let frame = Frame::new()
        .fill(p.raised)
        .stroke(egui::Stroke::new(1.0, p.edge))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(16, 10))
        .outer_margin(Margin::symmetric(0, 10));
    let bar = Panel::bottom("save-settings")
        .frame(frame)
        .resizable(false)
        .show_separator_line(false);
    let mut shown = dirty;
    bar.show_collapsible(ui, &mut shown, |ui| {
        if !dirty {
            ui.disable();
        }
        widgets::sides(
            ui,
            |ui| {
                let (icon, colour, text) = if finished.is_some() {
                    (Icon::Info, p.info, "You have unsaved changes.")
                } else {
                    (Icon::Problem, p.bad, "Fix the marked fields to save.")
                };
                widgets::icon(ui, icon, 18.0, colour);
                widgets::cut(ui, text);
            },
            |ui| {
                let save = Btn::new("Save settings").icon(Icon::Check).primary();
                if ui.add_enabled(finished.is_some(), save).clicked()
                    && let Some(config) = &finished
                {
                    cx.send(AppCommand::SaveConfig(Box::new(config.clone())));
                    state.form = Some((config.clone(), Draft::new(config)));
                }
                discard = ui.add(Btn::new("Discard").quiet()).clicked();
            },
        );
    });
    if discard {
        state.form = None;
    }
}

fn you(ui: &mut Ui, draft: &mut Draft) {
    widgets::card_heading(ui, "You", "");
    let error = draft.name_error();
    widgets::field(
        ui,
        "Your name",
        "Everyone in the room sees this.",
        error,
        |ui| widgets::text_box(ui, &mut draft.name, "Producer", MAX_DISPLAY_NAME),
    );
    let error = draft.sample_rate_error();
    widgets::field(
        ui,
        "Sample rate in Hz",
        "Look it up in FL Studio under Options, Audio settings. FL Studio does not tell other programs.",
        error,
        |ui| widgets::number_box(ui, &mut draft.sample_rate, "48000", 6),
    );
    let error = draft.buffer_error();
    widgets::field(
        ui,
        "Buffer length in samples",
        "In the same FL Studio window.",
        error,
        |ui| widgets::number_box(ui, &mut draft.buffer_size, "512", 6),
    );
}

fn rooms(ui: &mut Ui, draft: &mut Draft) {
    widgets::card_heading(ui, "Rooms", "");
    widgets::switch(
        ui,
        &mut draft.config.mdns_enabled,
        "Find rooms on this network",
    );
    widgets::muted_small(
        ui,
        "Your own room is announced with its name and address. The code is never announced.",
    );
    let role = &mut draft.config.default_role;
    let meaning = crate::app::role_meaning(*role);
    widgets::field(ui, "Role suggested for new people", meaning, None, |ui| {
        role_picker(ui, "default-role", role, 150.0)
    });
    let error = draft.port_error();
    widgets::field(
        ui,
        "Network port (UDP)",
        "Used when you host. The usual value is 47820.",
        error,
        |ui| widgets::number_box(ui, &mut draft.port, "47820", 5),
    );
}

fn live_sync(ui: &mut Ui, draft: &mut Draft) {
    let config = &mut draft.config;
    widgets::card_heading(ui, "Live sync", "");
    ui.label(theme::small("What to sync"));
    widgets::choices(ui, |ui| {
        for group in ParamGroup::ALL {
            let on = config.sync_groups.contains(&group);
            let button = Btn::new(group.label()).small().selected(on);
            let button = if on { button.icon(Icon::Check) } else { button };
            let response = ui.add(button);
            if response.clicked() {
                if on {
                    config.sync_groups.remove(&group);
                } else {
                    config.sync_groups.insert(group);
                }
            }
            if group == ParamGroup::Selection {
                response.on_hover_text(
                    "Follows which pattern, channel or track others select. This moves your view.",
                );
            }
        }
    });
    widgets::field(
        ui,
        "Updates per second",
        "How often a moving fader is sent. 30 suits most networks.",
        None,
        |ui| ui.add(Slider::new(&mut config.sync_rate_hz, 5..=60)),
    );
    widgets::switch(ui, &mut config.start_in_dry_run, "Start in preview only").on_hover_text(
        "Incoming edits are listed but not applied until you switch this off in the live session.",
    );
    widgets::switch(
        ui,
        &mut config.allow_remote_record,
        "Let others start recording",
    )
    .on_hover_text(
        "Off: nobody else can switch on Record or arm a track in your FL Studio. If your microphone is set up there, it could be recorded.",
    );
}

/// What to say about the chosen keyboard. `None` while the engine has not opened it yet.
fn keyboard_problem(cx: &Cx<'_>, wanted: Option<&String>) -> Option<&'static str> {
    if wanted.is_none() || cx.snap.config.keyboard.as_ref() != wanted {
        return None;
    }
    match cx.snap.keyboard.state {
        KeyboardState::Off | KeyboardState::Ready => None,
        KeyboardState::Missing => Some("This keyboard is not plugged in."),
        KeyboardState::Busy => Some(
            "Another program uses this keyboard, probably FL Studio. Switch it off there under Options > MIDI settings.",
        ),
    }
}

fn live_notes(ui: &mut Ui, cx: &Cx<'_>, draft: &mut Draft) {
    const NOBODY: &str = "Do not send notes";
    let config = &mut draft.config;
    widgets::card_heading(ui, "Live notes", "Notes only, no sound.");
    widgets::switch(ui, &mut config.jam_enabled, "Play live notes from others")
        .on_hover_text("They sound on the selected channel in your FL Studio.");
    let problem = keyboard_problem(cx, config.keyboard.as_ref());
    widgets::field(
        ui,
        "MIDI keyboard to send notes from",
        "Everybody in the room can hear what you play on it, if they switched live notes on.",
        problem,
        |ui| {
            let shown = config.keyboard.as_deref().unwrap_or(NOBODY).to_owned();
            let width = 260.0_f32.min(ui.available_width());
            widgets::dropdown(ui, "keyboard", width, &shown, |ui| {
                ui.selectable_value(&mut config.keyboard, None, NOBODY);
                for name in &cx.snap.keyboard.found {
                    ui.selectable_value(&mut config.keyboard, Some(name.clone()), name);
                }
            })
        },
    );
    let chosen = config.keyboard.is_some();
    motion::reveal(ui, "plays-here", chosen, |ui| {
        widgets::switch(
            ui,
            &mut config.keyboard_plays_here,
            "Also play it in my FL Studio",
        )
        .on_hover_text(
            "While MixerLink listens to the keyboard, FL Studio usually cannot. So MixerLink plays the notes there, on the selected channel. FL Studio must be linked.",
        );
    });
}

fn look(ui: &mut Ui, draft: &mut Draft) {
    let config = &mut draft.config;
    widgets::card_heading(ui, "Appearance", "");
    widgets::switch(ui, &mut config.high_contrast, "High contrast");
    widgets::field(ui, "Size of text and buttons", "", None, |ui| {
        let shown = format!("{} %", config.ui_scale_percent);
        widgets::dropdown(ui, "scale", 110.0, &shown, |ui| {
            for scale in SCALES {
                ui.selectable_value(&mut config.ui_scale_percent, scale, format!("{scale} %"));
            }
        })
    });
}

fn folder_row(
    ui: &mut Ui,
    cx: &mut Cx<'_>,
    label: &str,
    value: &mut Option<PathBuf>,
    standard: &str,
    purpose: Purpose,
) {
    let p = Palette::of(ui);
    ui.push_id(label, |ui| {
        ui.label(theme::small(label));
        let text = value
            .as_ref()
            .map_or_else(|| standard.to_owned(), |v| v.display().to_string());
        widgets::cut(ui, egui::RichText::new(text).color(p.muted));
        widgets::row(ui, |ui| {
            if ui
                .add_enabled(
                    !cx.dialogs.is_open(),
                    Btn::new("Choose folder").icon(Icon::Folder),
                )
                .clicked()
            {
                cx.dialogs.open(ui.ctx(), purpose);
            }
            if value.is_some() && ui.add(Btn::new("Use standard").quiet()).clicked() {
                *value = None;
            }
        });
    });
}

fn received_files(ui: &mut Ui, cx: &mut Cx<'_>, draft: &mut Draft) {
    widgets::card_heading(ui, "Received files", "");
    folder_row(
        ui,
        cx,
        "Save accepted files in",
        &mut draft.config.asset_dir,
        r"Documents\MixerLink",
        Purpose::ReceiveFolder,
    );
    let error = draft.max_file_error();
    widgets::field(
        ui,
        "Largest file in MB",
        "Bigger offers cannot be accepted.",
        error,
        |ui| widgets::number_box(ui, &mut draft.max_file, "500", 4),
    );
    let error = draft.quota_error();
    widgets::field(
        ui,
        "Space for all received files in MB",
        "MixerLink stops accepting files when this is full.",
        error,
        |ui| widgets::number_box(ui, &mut draft.quota, "10240", 7),
    );
}

fn folders(ui: &mut Ui, cx: &mut Cx<'_>, draft: &mut Draft) {
    widgets::card_heading(ui, "Plugin and FL Studio folders", "");
    let config = &mut draft.config;
    folder_row(
        ui,
        cx,
        "FL Studio user data",
        &mut config.fl_user_data_dir,
        "Found automatically",
        Purpose::FlUserFolder,
    );
    ui.label(theme::small("Extra plugin folders"));
    let mut remove = None;
    for (index, folder) in config.scan_dirs.iter().enumerate() {
        ui.push_id(index, |ui| {
            widgets::sides(
                ui,
                |ui| {
                    widgets::cut(ui, folder.display().to_string());
                },
                |ui| {
                    let button = Btn::new("Remove folder").icon(Icon::Trash);
                    if ui.add(button.icon_only().quiet().small()).clicked() {
                        remove = Some(index);
                    }
                },
            );
        });
    }
    if let Some(index) = remove {
        config.scan_dirs.remove(index);
    }
    if config.scan_dirs.is_empty() {
        widgets::muted_small(ui, "The usual VST and CLAP folders are always searched.");
    }
    let free = !cx.dialogs.is_open() && config.scan_dirs.len() < MAX_SCAN_DIRS;
    if ui
        .add_enabled(free, Btn::new("Add folder").icon(Icon::Plus))
        .clicked()
    {
        cx.dialogs.open(ui.ctx(), Purpose::ScanFolder);
    }
}

fn shared_data(ui: &mut Ui, cx: &mut Cx<'_>, state: &mut State) {
    let p = Palette::of(ui);
    widgets::card(ui, |ui| {
        widgets::card_heading(
            ui,
            "What others can see about your setup",
            "This is the exact data people in your room receive. It has no Windows user name, no computer name and no full folder paths.",
        );
        let Some(manifest) = &cx.snap.scan.manifest else {
            widgets::empty(
                ui,
                Icon::Search,
                "Nothing to share yet",
                "The list appears after the first plugin scan.",
            );
            return;
        };
        let count = manifest.plugins.len();
        let label = if state.show_shared {
            "Hide data"
        } else {
            "Show data"
        };
        let known = state
            .shared
            .as_ref()
            .is_some_and(|(shown, _)| Arc::ptr_eq(shown, manifest));
        if !known {
            let text = serde_json::to_string_pretty(manifest.as_ref()).unwrap_or_default();
            let lines = text.lines().map(str::to_owned).collect();
            state.shared = Some((Arc::clone(manifest), lines));
        }
        widgets::row(ui, |ui| {
            if ui.add(Btn::new(label).chevron(state.show_shared)).clicked() {
                state.show_shared = !state.show_shared;
            }
            if let Some((_, lines)) = &state.shared
                && ui
                    .add(Btn::new("Copy data").icon(Icon::Copy).confirms().quiet())
                    .clicked()
            {
                cx.copy(ui, "Shared data", lines.join("\n"));
            }
            ui.label(theme::small(format!("{count} plugins")).color(p.muted));
        });
        let Some((_, lines)) = &state.shared else {
            return;
        };
        motion::reveal(ui, "shared-data-box", state.show_shared, |ui| {
            Frame::new()
                .fill(p.field)
                .corner_radius(theme::RADIUS)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let height = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
                    ScrollArea::both()
                        .id_salt("shared-data")
                        .max_height(280.0)
                        .auto_shrink([false, true])
                        .show_rows(ui, height, lines.len(), |ui, range| {
                            for line in lines.get(range).unwrap_or_default() {
                                ui.add(egui::Label::new(theme::mono(safe(line))).extend());
                            }
                        });
                });
        });
    });
}

fn devices(ui: &mut Ui, cx: &mut Cx<'_>) {
    let p = Palette::of(ui);
    widgets::card(ui, |ui| {
        widgets::card_heading(
            ui,
            "Remembered devices",
            "They get in without asking you, but they still need the room code.",
        );
        if cx.snap.trusted.is_empty() {
            widgets::empty(
                ui,
                Icon::Person,
                "No remembered devices",
                "Switch on Remember this device when you approve somebody.",
            );
        }
        for (index, device) in cx.snap.trusted.iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            ui.push_id(device.device, |ui| {
                let name = safe(&device.name);
                widgets::sides(
                    ui,
                    |ui| {
                        widgets::person_tag(ui, &name, p.muted, 34.0);
                        ui.add_space(theme::S1);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            widgets::cut(ui, theme::bold(name.as_str()));
                            let seen = widgets::ago(cx.now_ms, device.last_seen_unix_ms);
                            let line = format!("Device {}, last seen {seen}", device.device.code());
                            widgets::cut(ui, theme::small(line).color(p.muted));
                        });
                    },
                    |ui| {
                        if ui.add(Btn::new("Forget")).clicked() {
                            *cx.confirm = Some(Confirm {
                                title: format!("Forget {name}?"),
                                body: "It has to ask you the next time it wants to join.".into(),
                                action: "Forget",
                                command: AppCommand::ForgetDevice(device.device),
                            });
                        }
                    },
                );
            });
        }
    });
    ui.add_space(S4);
}

fn banned(ui: &mut Ui, cx: &mut Cx<'_>) {
    if cx.snap.banned.is_empty() {
        return;
    }
    let p = Palette::of(ui);
    widgets::card(ui, |ui| {
        widgets::card_heading(
            ui,
            "Banned devices",
            "They are turned away even with the right room code. A new installation of MixerLink counts as a new device.",
        );
        for (index, device) in cx.snap.banned.iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            ui.push_id(("banned", device.device), |ui| {
                let name = safe(&device.name);
                widgets::sides(
                    ui,
                    |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            widgets::cut(ui, theme::bold(name.as_str()));
                            let line = format!("Device {}", device.device.code());
                            widgets::cut(ui, theme::small(line).color(p.muted));
                        });
                    },
                    |ui| {
                        if ui.add(Btn::new("Unban")).clicked() {
                            *cx.confirm = Some(Confirm {
                                title: format!("Unban {name}?"),
                                body: "This device may ask to join your rooms again. You still have to approve it.".into(),
                                action: "Unban",
                                command: AppCommand::Unban(device.device),
                            });
                        }
                    },
                );
            });
        }
    });
    ui.add_space(S4);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_draft_gives_back_the_same_settings() {
        let config = Config::default();
        assert_eq!(Draft::new(&config).build(), Some(config));
    }

    #[test]
    fn wrong_fields_block_saving() {
        let good = Draft::new(&Config::default());
        let broken: [fn(&mut Draft); 6] = [
            |d| d.name = " \u{202E} ".into(),
            |d| d.port = "80".into(),
            |d| d.sample_rate = "44.1".into(),
            |d| d.buffer_size = "0".into(),
            |d| d.max_file = "5000".into(),
            |d| d.quota = String::new(),
        ];
        for change in broken {
            let mut draft = good.clone();
            change(&mut draft);
            assert!(draft.build().is_none());
        }
        let mut draft = good;
        draft.sample_rate = " 44100 ".into();
        assert_eq!(draft.build().unwrap().sample_rate, Some(44_100));
    }

    #[test]
    fn picked_folders_land_in_the_form() {
        let config = Config::default();
        let mut state = State {
            form: Some((config.clone(), Draft::new(&config))),
            ..State::default()
        };
        let folder = [PathBuf::from("D:/VST")];
        assert!(state.take_paths(&Purpose::ScanFolder, &folder));
        assert!(state.take_paths(&Purpose::ScanFolder, &folder));
        assert!(!state.take_paths(&Purpose::SupportLog, &folder));
        assert_eq!(state.form.unwrap().1.config.scan_dirs, folder);
    }
}
