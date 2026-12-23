//! Every size limit in one place. `docs/INPUT_VALIDATION.md` mirrors this file.

/// Version of the network protocol. Peers with a different version are refused.
pub const PROTOCOL_VERSION: u16 = 1;
/// TLS application protocol name, so MixerLink never talks to other QUIC apps.
pub const ALPN: &[u8] = b"mixerlink/1";

/// Largest frame accepted before a peer has proven it knows the room code.
pub const MAX_HANDSHAKE_FRAME: usize = 4 * 1024;
/// Largest ordinary control frame.
pub const MAX_CONTROL_FRAME: usize = 64 * 1024;
/// Largest live-sync frame.
pub const MAX_SYNC_FRAME: usize = 64 * 1024;
/// Largest setup manifest frame.
pub const MAX_MANIFEST_FRAME: usize = 4 * 1024 * 1024;
/// Largest bulk frame (one file chunk plus its header, or the chunk hash list).
pub const MAX_BULK_FRAME: usize = 1024 * 1024;

/// File chunk size used for transfers.
pub const CHUNK_SIZE: usize = 256 * 1024;
/// Absolute ceiling for one transferred file. Users can only lower this.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Most chunks one file may have (`MAX_FILE_BYTES / CHUNK_SIZE`).
pub const MAX_CHUNKS: usize = 16 * 1024;

pub const MAX_PEERS: usize = 8;
pub const MAX_PLUGINS: usize = 5_000;
pub const MAX_FL_INSTALLS: usize = 16;
pub const MAX_OPS_PER_BATCH: usize = 256;

pub const MAX_DISPLAY_NAME: usize = 32;
pub const MAX_ROOM_NAME: usize = 48;
pub const MAX_NOTE: usize = 280;
pub const MAX_FILE_NAME: usize = 120;
pub const MAX_LABEL: usize = 64;

/// Highest indices MixerLink will address in FL Studio.
pub const MAX_MIXER_TRACK: u16 = 126;
pub const MAX_CHANNEL: u16 = 999;
pub const MAX_PATTERN: u16 = 999;
pub const MAX_STEP: u16 = 511;
pub const MAX_PLAYLIST_TRACK: u16 = 500;
pub const MAX_MIXER_SLOT: u16 = 9;
pub const MAX_PLUGIN_PARAM: u16 = 4239;
pub const MAX_EQ_BAND: u8 = 2;

pub const MIN_BPM: f32 = 10.0;
pub const MAX_BPM: f32 = 522.0;

/// SysEx: raw bytes carried by one frame (a multiple of 7, so packing is exact).
pub const SYSEX_CHUNK_RAW: usize = 168;
/// SysEx: largest complete frame on the wire, including `F0` and `F7`.
pub const SYSEX_MAX_FRAME: usize = 256;
/// SysEx: largest reassembled message.
pub const SYSEX_MAX_MESSAGE: usize = 16 * 1024;
/// SysEx: unfinished messages older than this are dropped.
pub const SYSEX_REASSEMBLY_TIMEOUT_MS: u64 = 2_000;
