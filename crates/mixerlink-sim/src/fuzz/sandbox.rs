//! Names from other people against the real file system.

use super::targets::{Outcome, Target};
use mixerlink_assets::{AssetLimits, Download, Offered, Sandbox};
use mixerlink_proto::control::{Note, OfferKind};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::{OfferId, PeerId};
use std::path::Path;

pub(super) const TARGET: Target = Target {
    name: "sandbox",
    run,
};

/// A complete small download whose name is the input. The file must end up inside the folder
/// with the right content, or nowhere.
fn run(data: &[u8]) -> Outcome {
    let Ok(path) = SafeRelPath::parse(&String::from_utf8_lossy(data)) else {
        return Ok(false);
    };
    let problem = |e: std::io::Error| format!("the test itself failed: {e}");
    let place = tempfile::tempdir().map_err(problem)?;
    let result = download(place.path(), path);
    let left = files_below(place.path(), 0).map_err(problem)?;
    let outside = left.iter().filter(|f| !f.starts_with("inbox/"));
    let outside: Vec<&String> = outside
        .filter(|f| *f != "source.wav" && *f != "source.flp")
        .collect();
    if !outside.is_empty() {
        return Err(format!("files outside the folder: {outside:?}"));
    }
    result
}

fn download(place: &Path, path: SafeRelPath) -> Outcome {
    let problem = |e: std::io::Error| format!("the test itself failed: {e}");
    let (kind, source, content) = if path.is_project() {
        (
            OfferKind::Checkpoint,
            "source.flp",
            b"FLhd\x06\0\0\0 a project".to_vec(),
        )
    } else {
        (
            OfferKind::Sample,
            "source.wav",
            b"RIFF\0\0\0\0WAVE a sound".to_vec(),
        )
    };
    let source = place.join(source);
    std::fs::write(&source, &content).map_err(problem)?;
    let file = Offered::prepare(&source, kind).map_err(|e| format!("own file refused: {e}"))?;
    let peer = PeerId([1; 16]);
    let mut offer = file.to_offer(OfferId([1; 16]), peer, Note::default(), None, 1);
    offer.path = path;

    let inbox = place.join("inbox");
    std::fs::create_dir(&inbox).map_err(problem)?;
    let sandbox = Sandbox::open(&inbox).map_err(|e| format!("folder refused: {e}"))?;
    let saved = Download::start(&sandbox, &offer, &AssetLimits::default()).and_then(|mut d| {
        d.on_header(file.header())?;
        d.on_chunk(0, &content)?;
        d.finish()
    });
    // For example a type that does not fit the content.
    let Ok(saved) = saved else {
        return Ok(false);
    };
    let inside = saved.canonicalize().map_err(problem)?;
    let inbox = inbox.canonicalize().map_err(problem)?;
    if !inside.starts_with(&inbox) {
        return Err("the file was saved outside the folder".to_owned());
    }
    if std::fs::read(&inside).map_err(problem)? != content {
        return Err("the saved file has another content".to_owned());
    }
    Ok(true)
}

fn files_below(folder: &Path, depth: usize) -> std::io::Result<Vec<String>> {
    let mut found = Vec::new();
    if depth > 32 {
        return Ok(found);
    }
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            let below = files_below(&entry.path(), depth + 1)?;
            found.extend(below.into_iter().map(|f| format!("{name}/{f}")));
        } else {
            found.push(name);
        }
    }
    Ok(found)
}
