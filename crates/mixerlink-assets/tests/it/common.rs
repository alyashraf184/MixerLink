use mixerlink_assets::{AssetError, AssetLimits, Download, Offered, Sandbox};
use mixerlink_proto::bulk::BulkMsg;
use mixerlink_proto::control::{FileOffer, OfferKind};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::{OfferId, PeerId};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub const CHUNK: usize = 256 * 1024;

/// A valid WAV start followed by `len - 12` bytes that depend on `seed`.
pub fn wav(len: usize, seed: u8) -> Vec<u8> {
    let mut data = b"RIFF\0\0\0\0WAVE".to_vec();
    data.extend((12..len).map(|i| (i / 7) as u8 ^ (i >> 11) as u8 ^ seed));
    data
}

pub fn limits() -> AssetLimits {
    AssetLimits {
        min_free_bytes: 0,
        ..AssetLimits::default()
    }
}

/// A sender folder and a receiver sandbox.
pub struct Setup {
    pub dir: TempDir,
    pub sandbox: Sandbox,
}

impl Setup {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = Sandbox::open(&dir.path().join("in")).unwrap();
        Self { dir, sandbox }
    }
    pub fn inbox(&self) -> PathBuf {
        self.dir.path().join("in")
    }
    pub fn part_count(&self) -> usize {
        fs::read_dir(self.inbox().join(".incoming")).map_or(0, Iterator::count)
    }
    /// Writes `data` as a local file and offers it under the name `target`.
    pub fn offer(&self, data: &[u8], target: &str) -> (Offered, FileOffer) {
        let hash = blake3::hash(data).to_hex();
        let ext = target.rsplit('.').next().unwrap();
        let path = self.dir.path().join(format!("{hash}.{ext}"));
        fs::write(&path, data).unwrap();
        let kind = if ext == "flp" {
            OfferKind::Checkpoint
        } else {
            OfferKind::Sample
        };
        let offered = Offered::prepare(&path, kind).unwrap();
        let mut offer = make_offer(&offered);
        offer.path = SafeRelPath::parse(target).unwrap();
        (offered, offer)
    }
    pub fn start(&self, offer: &FileOffer) -> Result<Download, AssetError> {
        Download::start(&self.sandbox, offer, &limits())
    }
    /// A download that has everything and only needs `finish`.
    pub fn complete(&self, data: &[u8], target: &str) -> Download {
        let (offered, offer) = self.offer(data, target);
        let mut download = self.start(&offer).unwrap();
        fetch(&offered, &mut download);
        download
    }
}

pub fn make_offer(offered: &Offered) -> FileOffer {
    offered.to_offer(
        OfferId([1; 16]),
        PeerId([2; 16]),
        Default::default(),
        None,
        0,
    )
}

pub fn wanted(msg: BulkMsg) -> Vec<u32> {
    let BulkMsg::Want(ranges) = msg else {
        panic!("expected Want, got {msg:?}");
    };
    ranges.iter().flat_map(|&(s, n)| s..s + n).collect()
}

pub fn chunk_bytes(offered: &Offered, index: u32) -> Vec<u8> {
    match offered.chunk(index).unwrap() {
        BulkMsg::Chunk { index: i, data } if i == index => data.0,
        other => panic!("expected chunk {index}, got {other:?}"),
    }
}

/// Runs the normal exchange and returns which chunks were transferred.
pub fn fetch(offered: &Offered, download: &mut Download) -> Vec<u32> {
    let want = wanted(download.on_header(offered.header()).unwrap());
    for &i in &want {
        download.on_chunk(i, &chunk_bytes(offered, i)).unwrap();
    }
    assert!(download.progress().is_complete());
    want
}

pub fn name(path: &Path) -> &str {
    path.file_name().unwrap().to_str().unwrap()
}
