//! The MixerLink window. It only knows `mixerlink_app::api`: it draws snapshots and
//! sends commands.

pub mod app;
pub mod brand;
pub mod dialogs;
pub mod icons;
pub mod motion;
pub mod screens;
pub mod screenshots;
pub mod theme;
pub mod widgets;

use app::App;
use eframe::egui::{ColorImage, IconData, ViewportBuilder};
use mixerlink_app::api::Backend;
use std::path::PathBuf;
use std::sync::Arc;

pub const MIN_SIZE: [f32; 2] = [960.0, 640.0];
/// The window starts maximized. This is its size once it is made smaller.
const START_SIZE: [f32; 2] = [1280.0, 800.0];

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Developer aid: walk through all screens, save pictures here, then quit.
    pub screenshot_dir: Option<PathBuf>,
}

/// Opens the window and returns when it is closed.
pub fn run(backend: Arc<dyn Backend>, options: Options) -> anyhow::Result<()> {
    open_window(Ok(backend), options)
}

/// Opens the window with an explanation instead of an engine. The demo still works.
pub fn run_without_engine(problem: String, options: Options) -> anyhow::Result<()> {
    open_window(Err(problem), options)
}

fn open_window(backend: Result<Arc<dyn Backend>, String>, options: Options) -> anyhow::Result<()> {
    let mut viewport = ViewportBuilder::default()
        .with_title("MixerLink")
        .with_app_id("MixerLink")
        .with_inner_size(START_SIZE)
        .with_min_inner_size(MIN_SIZE)
        // The pictures for the documentation need windows of a certain size.
        .with_maximized(options.screenshot_dir.is_none());
    if let Some(image) = decode_png(include_bytes!("../../../assets/icon-256.png")) {
        let [width, height] = image.resolution().map(|v| u32::try_from(v).unwrap_or(0));
        viewport = viewport.with_icon(IconData {
            rgba: image
                .pixels()
                .iter()
                .flat_map(|c| c.to_srgba_unmultiplied())
                .collect(),
            width,
            height,
        });
    }
    let native = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..eframe::NativeOptions::default()
    };
    let result = eframe::run_native(
        "MixerLink",
        native,
        Box::new(move |cc| {
            theme::install_fonts(&cc.egui_ctx, true);
            motion::set_enabled(&cc.egui_ctx, motion::wanted_by_windows());
            let mut app = App::new(&cc.egui_ctx, backend);
            Ok(match options.screenshot_dir {
                Some(dir) => Box::new(screenshots::Walker::new(app, dir)),
                None => {
                    app.greet();
                    Box::new(app)
                }
            })
        }),
    );
    result.map_err(|e| anyhow::anyhow!("The window could not open: {e}"))
}

/// Only used for our own pictures that are built into the program.
#[must_use]
pub fn decode_png(bytes: &[u8]) -> Option<ColorImage> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let size = [
        usize::try_from(image.width()).ok()?,
        usize::try_from(image.height()).ok()?,
    ];
    Some(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}
