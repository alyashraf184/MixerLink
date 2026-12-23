use crate::common::{Setup, name, wav};
use mixerlink_assets::{AssetError, Sandbox};
use mixerlink_proto::path_rules::SafeRelPath;
use proptest::prelude::*;
use std::fs;
use std::path::Path;
use std::process::Command;

/// A junction is a folder link that needs no administrator rights.
fn junction(link: &Path, target: &Path) {
    let done = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, target])
        .output()
        .unwrap();
    assert!(done.status.success(), "mklink failed");
}

#[test]
fn root_must_be_a_local_folder() {
    for bad in [
        r"\\server\share\x",
        r"\\?\UNC\server\share",
        r"\\.\C:\x",
        "relative",
        r"C:relative",
        r"\no-drive",
        "",
    ] {
        assert_eq!(
            Sandbox::open(Path::new(bad)).err(),
            Some(AssetError::BadFolder),
            "{bad}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    fs::write(&file, "x").unwrap();
    assert!(Sandbox::open(&file).is_err());
    let made = Sandbox::open(&dir.path().join("new").join("deep")).unwrap();
    assert!(made.root().is_dir());
}

#[test]
fn linked_root_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link");
    junction(&link, &dir.path().join("elsewhere"));
    assert!(Sandbox::open(&link).is_err());
    fs::create_dir(dir.path().join("elsewhere")).unwrap();
    assert_eq!(Sandbox::open(&link).err(), Some(AssetError::LinkInPath));
}

#[test]
fn links_inside_the_folder_are_not_followed() {
    let t = Setup::new();
    let outside = t.dir.path().join("outside");
    fs::create_dir_all(outside.join("sub")).unwrap();
    junction(&t.inbox().join("drums"), &outside);
    for target in ["drums/a.wav", "DRUMS/sub/a.wav", "drums/new/a.wav"] {
        let (_, offer) = t.offer(&wav(100, 1), target);
        assert_eq!(t.start(&offer).err(), Some(AssetError::LinkInPath));
    }
    // The link appears while the download is running.
    let download = t.complete(&wav(100, 1), "late/a.wav");
    junction(&t.inbox().join("late"), &outside);
    assert_eq!(download.finish(), Err(AssetError::LinkInPath));
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(fs::read_dir(outside.join("sub")).unwrap().count(), 0);
}

#[test]
fn linked_incoming_folder_is_refused() {
    let t = Setup::new();
    let outside = t.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    junction(&t.inbox().join(".incoming"), &outside);
    let (_, offer) = t.offer(&wav(100, 1), "a.wav");
    assert_eq!(t.start(&offer).err(), Some(AssetError::LinkInPath));
    assert_eq!(
        t.sandbox.remove_stale_parts(std::time::Duration::ZERO),
        Err(AssetError::LinkInPath)
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn the_incoming_folder_is_private() {
    let t = Setup::new();
    for target in [".incoming/a.wav", ".INCOMING/a.wav", ".incoming/x/a.wav"] {
        let (_, offer) = t.offer(&wav(100, 1), target);
        assert_eq!(t.start(&offer).err(), Some(AssetError::OutsideFolder));
    }
}

#[test]
fn a_file_where_a_folder_is_needed() {
    let t = Setup::new();
    fs::write(t.inbox().join("drums"), "x").unwrap();
    let (_, offer) = t.offer(&wav(100, 1), "drums/a.wav");
    assert_eq!(t.start(&offer).err(), Some(AssetError::BadFolder));
}

#[test]
fn path_length() {
    let t = Setup::new();
    let root = t.sandbox.root().to_str().unwrap().encode_utf16().count();
    // root \ folder \ name.wav plus six characters for " (999)" gives exactly 259.
    let folder = "f".repeat(80);
    let rest = 259 - 6 - root - 1 - folder.len() - 1;
    let target = |len: usize| format!("{folder}/{}.wav", "n".repeat(len - 4));
    if rest > 120 {
        return; // Very short temp folder: the name rule applies before the length rule.
    }
    let path = t.complete(&wav(100, 1), &target(rest)).finish().unwrap();
    assert!(fs::metadata(path).unwrap().is_file());
    let (_, offer) = t.offer(&wav(100, 1), &target(rest + 1));
    assert_eq!(t.start(&offer).err(), Some(AssetError::PathTooLong));
}

#[test]
fn errors_do_not_reveal_folders() {
    let t = Setup::new();
    let user_path = t.dir.path().to_str().unwrap();
    fs::write(t.inbox().join(".incoming"), "a file is in the way").unwrap();
    let (_, offer) = t.offer(&wav(100, 1), "a.wav");
    let error = t.start(&offer).err().unwrap();
    assert!(!format!("{error} {error:?}").contains(user_path));
}

#[test]
fn hostile_names_never_become_paths() {
    for bad in [
        "../a.wav",
        "a/../../b.wav",
        "/a.wav",
        r"..\a.wav",
        r"C:\a.wav",
        "C:a.wav",
        r"\\server\share\a.wav",
        "a.wav:stream.wav",
        "NUL.wav",
        "com1.wav",
        "a.wav.",
        "a.wav ",
        "a.exe",
        "a.wav.exe",
        "a\0.wav",
        "x\u{202E}vaw.exe",
    ] {
        assert!(SafeRelPath::parse(bad).is_err(), "{bad:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever text a peer sends: the file lands inside the folder or nowhere.
    #[test]
    fn saved_files_stay_inside(
        parts in proptest::collection::vec("[a-zA-Z0-9 ._~$é-]{1,12}|\\.\\.|\\.incoming|CON", 0..4),
        stem in "[a-zA-Z0-9 ._~$:\\\\é-]{1,12}",
    ) {
        let text = parts.into_iter().chain([format!("{stem}.wav")]).collect::<Vec<_>>().join("/");
        prop_assume!(SafeRelPath::parse(&text).is_ok());
        let t = Setup::new();
        let (_, offer) = t.offer(&wav(100, 1), &text);
        if t.start(&offer).is_err() {
            return Ok(());
        }
        if let Ok(path) = t.complete(&wav(100, 1), &text).finish() {
            let real = path.canonicalize().unwrap();
            prop_assert!(real.starts_with(t.inbox().canonicalize().unwrap()));
            prop_assert_eq!(name(&real), text.rsplit('/').next().unwrap());
        }
    }
}
