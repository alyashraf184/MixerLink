//! Windows file dialogs. Each runs on its own thread, so the window never freezes.

use mixerlink_app::api::{AppCommand, ReportFormat};
use mixerlink_proto::OfferId;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};

/// What the chosen path is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    ExportReport(ReportFormat),
    OfferProject { note: String },
    OfferSamples,
    AcceptInto(OfferId),
    RestoreBackup { id: String, name: String },
    SupportLog,
    ScanFolder,
    FlUserFolder,
    ReceiveFolder,
}

#[derive(Debug)]
pub struct Dialogs {
    sender: SyncSender<Option<(Purpose, Vec<PathBuf>)>>,
    receiver: Receiver<Option<(Purpose, Vec<PathBuf>)>>,
    open: bool,
}

impl Default for Dialogs {
    fn default() -> Self {
        let (sender, receiver) = sync_channel(1);
        Self {
            sender,
            receiver,
            open: false,
        }
    }
}

impl Dialogs {
    /// Only one dialog at a time; further requests are ignored until it closes.
    pub fn open(&mut self, ctx: &egui::Context, purpose: Purpose) {
        if self.open {
            return;
        }
        let sender = self.sender.clone();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let paths = ask(&purpose);
                let answer = (!paths.is_empty()).then_some((purpose, paths));
                // Fails only when the window is already gone.
                let _ = sender.send(answer);
                ctx.request_repaint();
            });
        self.open = started.is_ok();
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// The answer of a dialog that was just confirmed.
    pub fn take(&mut self) -> Option<(Purpose, Vec<PathBuf>)> {
        match self.receiver.try_recv() {
            Ok(answer) => {
                self.open = false;
                answer
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }
}

fn ask(purpose: &Purpose) -> Vec<PathBuf> {
    let dialog = rfd::FileDialog::new();
    let one = |path: Option<PathBuf>| path.into_iter().collect();
    match purpose {
        Purpose::ExportReport(format) => {
            let (name, ending, title) = match format {
                ReportFormat::Markdown => ("setup-report.md", "md", "Text report"),
                ReportFormat::Json => ("setup-report.json", "json", "Data file"),
            };
            one(dialog
                .set_title("Save setup report")
                .set_file_name(name)
                .add_filter(title, &[ending])
                .save_file())
        }
        Purpose::OfferProject { .. } => one(dialog
            .set_title("Choose a project to offer")
            .add_filter("FL Studio project", &["flp"])
            .pick_file()),
        Purpose::OfferSamples => dialog
            .set_title("Choose samples to offer")
            .add_filter("Audio", &mixerlink_proto::path_rules::SAMPLE_EXTENSIONS)
            .pick_files()
            .unwrap_or_default(),
        Purpose::RestoreBackup { name, .. } => one(dialog
            .set_title("Save a copy of the backup")
            .set_file_name(name)
            .save_file()),
        Purpose::SupportLog => one(dialog
            .set_title("Save support log")
            .set_file_name("mixerlink-support.txt")
            .add_filter("Text", &["txt"])
            .save_file()),
        Purpose::AcceptInto(_) => one(dialog.set_title("Save the file in").pick_folder()),
        Purpose::ScanFolder => one(dialog.set_title("Add a plugin folder").pick_folder()),
        Purpose::FlUserFolder => one(dialog.set_title("FL Studio user data folder").pick_folder()),
        Purpose::ReceiveFolder => one(dialog.set_title("Folder for received files").pick_folder()),
    }
}

/// The engine command for an answer; `None` when the answer belongs to a settings field.
#[must_use]
pub fn command_for(purpose: Purpose, mut paths: Vec<PathBuf>) -> Option<AppCommand> {
    if purpose == Purpose::OfferSamples {
        return Some(AppCommand::OfferSamples(paths));
    }
    let path = paths.pop()?;
    match purpose {
        Purpose::ExportReport(format) => Some(AppCommand::ExportCompat { path, format }),
        Purpose::OfferProject { note } => Some(AppCommand::OfferCheckpoint { path, note }),
        Purpose::AcceptInto(offer) => Some(AppCommand::AcceptOffer {
            offer,
            folder: Some(path),
        }),
        Purpose::RestoreBackup { id, .. } => Some(AppCommand::RestoreBackup {
            id,
            destination: path,
        }),
        Purpose::SupportLog => Some(AppCommand::ExportSupportLog { path }),
        Purpose::OfferSamples
        | Purpose::ScanFolder
        | Purpose::FlUserFolder
        | Purpose::ReceiveFolder => None,
    }
}
