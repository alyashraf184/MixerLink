//! Developer aid: `--demo --screenshot-dir <folder>` walks through every screen,
//! saves a PNG of each, and closes the window.

use crate::app::{App, Screen};
use egui::{ColorImage, Context, ViewportCommand, vec2};
use mixerlink_app::api::AppCommand;
use mixerlink_proto::RoomId;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

/// Time for the window to settle after a change.
const SETTLE: Duration = Duration::from_millis(700);
const GIVE_UP: Duration = Duration::from_secs(20);

struct Shot {
    name: String,
    size: [f32; 2],
    /// Pixels per point; 2.0 shows how a 200 % display looks.
    scale: f32,
    screen: Screen,
    before: Before,
    wait: Duration,
}

#[derive(Clone, Copy)]
enum Before {
    Nothing,
    Leave,
    Join,
    HighContrast(bool),
    Greet,
}

pub struct Walker {
    app: App,
    folder: PathBuf,
    shots: std::vec::IntoIter<Shot>,
    current: Option<(Shot, Instant, bool)>,
    sender: SyncSender<Arc<ColorImage>>,
    receiver: Receiver<Arc<ColorImage>>,
}

impl std::fmt::Debug for Walker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Walker").finish_non_exhaustive()
    }
}

fn plan() -> Vec<Shot> {
    let mut shots = Vec::new();
    let mut add = |folder: &str, size, scale, name: &str, screen, before, wait| {
        shots.push(Shot {
            name: format!("{folder}-{name}"),
            size,
            scale,
            screen,
            before,
            wait,
        });
    };
    let screens = [
        ("home", Screen::Home),
        ("setup-match", Screen::Matrix),
        ("live", Screen::Live),
        ("files", Screen::Files),
        ("fl-studio", Screen::Link),
        ("settings", Screen::Settings),
    ];
    // About what a maximized window has on a usual screen; `docs/screenshots` shows these.
    let docs = [1600.0, 900.0];
    let (large, small) = ([1280.0, 800.0], [960.0, 640.0]);
    for (folder, size, scale) in [
        ("docs", docs, 1.0),
        ("1280x800", large, 1.0),
        ("960x640", small, 1.0),
        ("scale200", large, 2.0),
    ] {
        for (name, screen) in screens {
            // The buttons under a new person only work after a moment.
            let wait = if screen == Screen::Home {
                SETTLE * 2
            } else {
                SETTLE
            };
            add(folder, size, scale, name, screen, Before::Nothing, wait);
        }
    }
    for (index, (name, screen)) in screens.into_iter().enumerate() {
        let before = if index == 0 {
            Before::HighContrast(true)
        } else {
            Before::Nothing
        };
        add("contrast", large, 1.0, name, screen, before, SETTLE);
    }
    let off = Before::HighContrast(false);
    let lobby = [("docs", docs), ("1280x800", large), ("960x640", small)];
    add("1280x800", large, 1.0, "home", Screen::Home, off, SETTLE);
    for (index, (folder, size)) in lobby.into_iter().enumerate() {
        let before = if index == 0 {
            Before::Leave
        } else {
            Before::Nothing
        };
        add(folder, size, 1.0, "lobby", Screen::Home, before, SETTLE);
    }
    let guest = [
        ("live-joined", Screen::Live, Before::Join, 4.0),
        ("home-joined", Screen::Home, Before::Nothing, 0.7),
    ];
    for (name, screen, before, wait) in guest {
        let wait = Duration::from_secs_f32(wait);
        add("docs", docs, 1.0, name, screen, before, wait);
    }
    for (name, screen, ..) in guest {
        add(
            "1280x800",
            large,
            1.0,
            name,
            screen,
            Before::Nothing,
            SETTLE,
        );
    }
    // Last, because the program only opens after its button was pressed.
    let film = Duration::from_secs(3);
    add(
        "docs",
        docs,
        1.0,
        "welcome",
        Screen::Home,
        Before::Greet,
        film,
    );
    shots
}

impl Walker {
    #[must_use]
    pub fn new(mut app: App, folder: PathBuf) -> Self {
        app.follow_scale = false;
        let (sender, receiver) = sync_channel(1);
        Self {
            app,
            folder,
            shots: plan().into_iter(),
            current: None,
            sender,
            receiver,
        }
    }

    fn prepare(&mut self, ctx: &Context, shot: &Shot) {
        // Fixed pixels, whatever scaling the monitor uses.
        ctx.set_pixels_per_point(shot.scale);
        resize(ctx, shot);
        self.app.screen = shot.screen;
        match shot.before {
            Before::Nothing => {}
            Before::Leave => self.app.send(AppCommand::LeaveRoom),
            Before::Join => self.app.send(AppCommand::JoinDiscovered {
                room: RoomId([31; 16]),
                code: "K7QF-9M2X-TR4B".into(),
            }),
            Before::HighContrast(on) => self.app.force_contrast(on),
            Before::Greet => self.app.greet(),
        }
        self.app.hide_messages = shot.name.starts_with("docs") || shot.name.starts_with("1280x800");
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn step(&mut self, ctx: &Context) -> Result<(), String> {
        ctx.request_repaint_after(Duration::from_millis(50));
        let Some((shot, since, asked)) = &mut self.current else {
            match self.shots.next() {
                Some(shot) => {
                    self.prepare(ctx, &shot);
                    self.current = Some((shot, Instant::now(), false));
                }
                None => ctx.send_viewport_cmd(ViewportCommand::Close),
            }
            return Ok(());
        };
        if !*asked && since.elapsed() >= shot.wait {
            *asked = true;
            let sender = self.sender.clone();
            let ctx_again = ctx.clone();
            ctx.request_screenshot(move |image| {
                // Fails only when the window is closing.
                let _ = sender.try_send(image);
                ctx_again.request_repaint();
            });
        }
        if let Ok(image) = self.receiver.try_recv() {
            let expected = shot.size.map(|v| v as usize);
            if image.resolution() != expected {
                // The new scale was not in use yet when the size was set; try again.
                if since.elapsed() > shot.wait + GIVE_UP {
                    return Err(format!("the window cannot get the size for {}", shot.name));
                }
                *asked = false;
                resize(ctx, shot);
                return Ok(());
            }
            let path = self.folder.join(format!("{}.png", shot.name));
            save(&image, &path)?;
            self.current = None;
        } else if since.elapsed() > shot.wait + GIVE_UP {
            return Err(format!("no picture for {}", shot.name));
        }
        Ok(())
    }
}

fn resize(ctx: &Context, shot: &Shot) {
    let [width, height] = shot.size;
    let size = vec2(width, height) / shot.scale;
    ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(size));
    ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
}

fn save(image: &ColorImage, path: &std::path::Path) -> Result<(), String> {
    let failed = |e: &dyn std::fmt::Display| format!("cannot save {}: {e}", path.display());
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| failed(&e))?;
    }
    let [width, height] = image.resolution().map(|v| u32::try_from(v).unwrap_or(0));
    let bytes: Vec<u8> = image
        .pixels()
        .iter()
        .flat_map(|c| [c.r(), c.g(), c.b()])
        .collect();
    image::RgbImage::from_raw(width, height, bytes)
        .ok_or_else(|| failed(&"wrong size"))?
        .save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| failed(&e))
}

impl eframe::App for Walker {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.show(ui);
        if let Err(problem) = self.step(ui.ctx()) {
            tracing::error!("{problem}");
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
    }
}
