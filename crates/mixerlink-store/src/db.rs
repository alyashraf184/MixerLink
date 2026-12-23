//! The embedded database: remembered devices, bans, plugin aliases, room history, audit log.
//!
//! Every write is one transaction that is on disk when the call returns.

use crate::{StoreError, fsutil};
use mixerlink_proto::compat::AliasRule;
use mixerlink_proto::control::{DisplayName, Role, RoomName};
use mixerlink_proto::{DeviceId, RoomId, Text};
use redb::{
    Database, DatabaseError, Key, ReadableDatabase, ReadableTable, ReadableTableMetadata,
    StorageError, Table, TableDefinition, TableError, WriteTransaction,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

const SCHEMA_VERSION: u32 = 1;
/// First byte of every stored value, so the format can change later.
const ROW_VERSION: u8 = 1;
const CACHE_BYTES: usize = 4 * 1024 * 1024;

pub const MAX_TRUSTED: usize = 1_000;
pub const MAX_BANNED: usize = 10_000;
pub const MAX_ALIASES: usize = 2_000;
pub const MAX_ALIAS_FILE: usize = 1024 * 1024;
pub const MAX_ROOM_HISTORY: usize = 100;
/// Audit entries kept, once for the important kinds and once for the frequent ones.
pub const MAX_AUDIT: usize = 5_000;

type Rows<K> = TableDefinition<'static, K, &'static [u8]>;
const META: TableDefinition<&str, u32> = TableDefinition::new("meta");
const TRUSTED: Rows<&[u8; 32]> = TableDefinition::new("trusted_devices");
const BANNED: Rows<&[u8; 32]> = TableDefinition::new("banned_devices");
const ALIASES: Rows<&str> = TableDefinition::new("aliases");
const ROOMS: Rows<u64> = TableDefinition::new("room_history");
const AUDIT: Rows<u64> = TableDefinition::new("audit_log");
/// Decisions and other rare events; see [`AuditKind::is_frequent`].
const AUDIT_IMPORTANT: Rows<u64> = TableDefinition::new("audit_important");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device: DeviceId,
    pub name: DisplayName,
    pub role: Role,
    pub first_seen_unix_ms: u64,
    pub last_seen_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BannedDevice {
    pub device: DeviceId,
    pub name: DisplayName,
    pub banned_unix_ms: u64,
}

/// A room this computer was in. The room code is deliberately not stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomHistoryEntry {
    pub room: RoomId,
    pub name: RoomName,
    pub hosted: bool,
    /// Where the host was, when we joined somebody else's room.
    pub host_addr: Option<SocketAddr>,
    pub started_unix_ms: u64,
    pub ended_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AuditKind {
    RoomOpened,
    RoomClosed,
    JoinApproved,
    JoinDenied,
    WrongRoomCode,
    RoleChanged,
    Kicked,
    Banned,
    Unbanned,
    DeviceTrusted,
    DeviceForgotten,
    FileOffered,
    FileSent,
    FileReceived,
    FileRejected,
    BackupCreated,
    BackupRestored,
    BackupDeleted,
    ScriptInstalled,
    ScriptRemoved,
    DeviceKeyCreated,
    StorageRecovered,
}

impl AuditKind {
    /// Events that other people can cause as often as they like. They have their own place
    /// in the log, so they cannot push out a ban or an approval.
    #[must_use]
    pub const fn is_frequent(self) -> bool {
        matches!(
            self,
            Self::WrongRoomCode
                | Self::FileOffered
                | Self::FileSent
                | Self::FileReceived
                | Self::FileRejected
                | Self::BackupCreated
        )
    }
}

/// One security-relevant event. Never put room codes, keys or full paths in `detail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at_unix_ms: u64,
    pub kind: AuditKind,
    pub device: Option<DeviceId>,
    pub detail: Text<200>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenOutcome {
    Opened,
    Created,
    /// The file was damaged. It was renamed to `backup` and an empty database was made.
    /// Tell the user: trusted devices **and bans** are gone.
    Recovered {
        backup: PathBuf,
    },
}

/// Alias file for sharing between users.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasFile {
    version: u32,
    aliases: Vec<AliasRule>,
}

enum OpenFailure {
    Damaged,
    Other(StoreError),
}

/// Handle to the open database. All methods block; `&self` is enough, so an `Arc` can share it.
#[derive(Debug)]
pub struct Store {
    db: Database,
}

impl Store {
    /// Opens or creates the database. Only one process can have it open at a time.
    pub fn open(path: &Path) -> Result<(Self, OpenOutcome), StoreError> {
        let existed = match std::fs::metadata(path) {
            Ok(meta) => meta.len() > 0,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(StoreError::io("open the database")(e)),
        };
        match Self::try_open(path) {
            Ok(store) if existed => Ok((store, OpenOutcome::Opened)),
            Ok(store) => Ok((store, OpenOutcome::Created)),
            Err(OpenFailure::Damaged) => {
                let backup = fsutil::set_aside(path)?;
                tracing::warn!("the database was damaged and has been set aside");
                match Self::try_open(path) {
                    Ok(store) => Ok((store, OpenOutcome::Recovered { backup })),
                    Err(OpenFailure::Damaged) => {
                        Err(StoreError::Database("a new database is unusable".into()))
                    }
                    Err(OpenFailure::Other(e)) => Err(e),
                }
            }
            Err(OpenFailure::Other(e)) => Err(e),
        }
    }

    fn try_open(path: &Path) -> Result<Self, OpenFailure> {
        let db = Database::builder()
            .set_cache_size(CACHE_BYTES)
            // The file stays small, and without this redb may panic on a damaged file.
            .set_check_integrity_on_open(true)
            .create(path)
            .map_err(classify_open)?;
        let store = Self { db };
        let found = store.prepare_schema()?;
        if found == SCHEMA_VERSION {
            Ok(store)
        } else if found > SCHEMA_VERSION {
            Err(OpenFailure::Other(StoreError::NewerDatabase { found }))
        } else {
            Err(OpenFailure::Damaged)
        }
    }

    /// Creates missing tables and returns the version of the file.
    fn prepare_schema(&self) -> Result<u32, OpenFailure> {
        let other = |e: StoreError| OpenFailure::Other(e);
        let tx = self.db.begin_write().map_err(|e| other(e.into()))?;
        let found = {
            let mut meta = tx.open_table(META).map_err(classify_table)?;
            let stored = meta
                .get("schema_version")
                .map_err(classify_storage)?
                .map(|v| v.value());
            match stored {
                Some(version) => version,
                None => {
                    meta.insert("schema_version", SCHEMA_VERSION)
                        .map_err(classify_storage)?;
                    SCHEMA_VERSION
                }
            }
        };
        if found != SCHEMA_VERSION {
            return Ok(found);
        }
        tx.open_table(TRUSTED).map_err(classify_table)?;
        tx.open_table(BANNED).map_err(classify_table)?;
        tx.open_table(ALIASES).map_err(classify_table)?;
        tx.open_table(ROOMS).map_err(classify_table)?;
        tx.open_table(AUDIT).map_err(classify_table)?;
        tx.open_table(AUDIT_IMPORTANT).map_err(classify_table)?;
        tx.commit().map_err(|e| other(e.into()))?;
        Ok(found)
    }

    // --- remembered devices ---

    /// Remembers a device, or updates its name and role. The first-seen time is kept.
    pub fn trust_device(
        &self,
        device: DeviceId,
        name: &DisplayName,
        role: Role,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        if role == Role::Host {
            return Err(StoreError::HostRole);
        }
        self.write(|tx| {
            if tx.open_table(BANNED)?.get(&device.0)?.is_some() {
                return Err(StoreError::DeviceBanned);
            }
            let mut table = tx.open_table(TRUSTED)?;
            let old: Option<TrustedDevice> =
                table.get(&device.0)?.and_then(|row| decode(row.value()));
            if old.is_none() {
                room_for_one(&table, "trusted devices", MAX_TRUSTED)?;
            }
            let row = TrustedDevice {
                device,
                name: name.clone(),
                role,
                first_seen_unix_ms: old.map_or(now_ms, |o| o.first_seen_unix_ms),
                last_seen_unix_ms: now_ms,
            };
            table.insert(&device.0, encode(&row)?.as_slice())?;
            Ok(())
        })
    }

    /// Updates name and time of a remembered device. `false` if it is not remembered.
    pub fn mark_seen(
        &self,
        device: DeviceId,
        name: &DisplayName,
        now_ms: u64,
    ) -> Result<bool, StoreError> {
        self.write(|tx| {
            let mut table = tx.open_table(TRUSTED)?;
            let old: Option<TrustedDevice> =
                table.get(&device.0)?.and_then(|row| decode(row.value()));
            let Some(mut row) = old else {
                return Ok(false);
            };
            row.name = name.clone();
            row.last_seen_unix_ms = now_ms;
            table.insert(&device.0, encode(&row)?.as_slice())?;
            Ok(true)
        })
    }

    /// `false` if the device was not remembered.
    pub fn forget_device(&self, device: DeviceId) -> Result<bool, StoreError> {
        self.write(|tx| Ok(tx.open_table(TRUSTED)?.remove(&device.0)?.is_some()))
    }

    pub fn trusted_devices(&self) -> Result<Vec<TrustedDevice>, StoreError> {
        self.read_all(TRUSTED)
    }

    /// The shape `mixerlink-net` wants.
    pub fn trusted_roles(&self) -> Result<HashMap<DeviceId, Role>, StoreError> {
        let devices = self.trusted_devices()?;
        Ok(devices.into_iter().map(|d| (d.device, d.role)).collect())
    }

    // --- bans ---

    /// Bans a device and forgets any trust in it, in one step.
    pub fn ban_device(
        &self,
        device: DeviceId,
        name: &DisplayName,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        self.write(|tx| {
            tx.open_table(TRUSTED)?.remove(&device.0)?;
            let mut table = tx.open_table(BANNED)?;
            if table.get(&device.0)?.is_none() {
                room_for_one(&table, "banned devices", MAX_BANNED)?;
            }
            let row = BannedDevice {
                device,
                name: name.clone(),
                banned_unix_ms: now_ms,
            };
            table.insert(&device.0, encode(&row)?.as_slice())?;
            Ok(())
        })
    }

    /// `false` if the device was not banned.
    pub fn unban_device(&self, device: DeviceId) -> Result<bool, StoreError> {
        self.write(|tx| Ok(tx.open_table(BANNED)?.remove(&device.0)?.is_some()))
    }

    pub fn banned_devices(&self) -> Result<Vec<BannedDevice>, StoreError> {
        self.read_all(BANNED)
    }

    /// Uses only the keys, so a ban still counts when its details cannot be read.
    pub fn banned_ids(&self) -> Result<HashSet<DeviceId>, StoreError> {
        let table = self.db.begin_read()?.open_table(BANNED)?;
        let mut ids = HashSet::new();
        for row in table.iter()? {
            ids.insert(DeviceId(*row?.0.value()));
        }
        Ok(ids)
    }

    // --- aliases ---

    pub fn aliases(&self) -> Result<Vec<AliasRule>, StoreError> {
        self.read_all(ALIASES)
    }

    /// Adds a rule, or replaces the one with the same `from`.
    pub fn set_alias(&self, rule: &AliasRule) -> Result<(), StoreError> {
        self.write(|tx| insert_alias(&mut tx.open_table(ALIASES)?, rule))
    }

    /// `false` if there was no such rule.
    pub fn remove_alias(&self, from: &str) -> Result<bool, StoreError> {
        self.write(|tx| Ok(tx.open_table(ALIASES)?.remove(from)?.is_some()))
    }

    pub fn export_aliases(&self) -> Result<String, StoreError> {
        let file = AliasFile {
            version: 1,
            aliases: self.aliases()?,
        };
        let text = serde_json::to_string_pretty(&file).map_err(|_| StoreError::Encode)?;
        // Nobody could import a larger file again.
        if text.len() > MAX_ALIAS_FILE {
            return Err(StoreError::AliasFileTooLarge);
        }
        Ok(text)
    }

    /// Adds the rules of an alias file. Either all of them are added or none.
    pub fn import_aliases(&self, json: &str) -> Result<usize, StoreError> {
        if json.len() > MAX_ALIAS_FILE {
            return Err(StoreError::AliasFileTooLarge);
        }
        let file: AliasFile =
            serde_json::from_str(json).map_err(|_| StoreError::AliasFileInvalid)?;
        if file.version != 1 {
            return Err(StoreError::AliasFileInvalid);
        }
        self.write(|tx| {
            let mut table = tx.open_table(ALIASES)?;
            for rule in &file.aliases {
                insert_alias(&mut table, rule)?;
            }
            Ok(file.aliases.len())
        })
    }

    // --- history and audit log ---

    /// Adds a room, or updates it when it is already listed. Keeps the last 100.
    pub fn record_room(&self, entry: &RoomHistoryEntry) -> Result<(), StoreError> {
        self.write(|tx| {
            let mut table = tx.open_table(ROOMS)?;
            table.retain(|_, row| {
                decode::<RoomHistoryEntry>(row).is_some_and(|old| old.room != entry.room)
            })?;
            append(&mut table, entry, MAX_ROOM_HISTORY)
        })
    }

    /// Newest first.
    pub fn room_history(&self) -> Result<Vec<RoomHistoryEntry>, StoreError> {
        self.newest(ROOMS, MAX_ROOM_HISTORY)
    }

    pub fn clear_room_history(&self) -> Result<(), StoreError> {
        self.write(|tx| Ok(tx.open_table(ROOMS)?.retain(|_, _| false)?))
    }

    /// Adds an event. The oldest beyond 5000 are dropped, separately for frequent and
    /// important ones.
    pub fn audit(&self, entry: &AuditEntry) -> Result<(), StoreError> {
        let table = if entry.kind.is_frequent() {
            AUDIT
        } else {
            AUDIT_IMPORTANT
        };
        self.write(|tx| append(&mut tx.open_table(table)?, entry, MAX_AUDIT))
    }

    /// All events, newest first.
    pub fn audit_log(&self, limit: usize) -> Result<Vec<AuditEntry>, StoreError> {
        let mut all: Vec<AuditEntry> = self.newest(AUDIT_IMPORTANT, limit)?;
        all.extend(self.newest::<AuditEntry>(AUDIT, limit)?);
        all.sort_by_key(|entry| std::cmp::Reverse(entry.at_unix_ms));
        all.truncate(limit);
        Ok(all)
    }

    // --- helpers ---

    /// Runs `work` in one transaction; an error undoes everything it did.
    fn write<T>(
        &self,
        work: impl FnOnce(&WriteTransaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let tx = self.db.begin_write()?;
        let result = work(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn read_all<K: Key + 'static, T: DeserializeOwned>(
        &self,
        table: Rows<K>,
    ) -> Result<Vec<T>, StoreError> {
        let table = self.db.begin_read()?.open_table(table)?;
        let mut rows = Vec::new();
        for row in table.iter()? {
            rows.extend(decode(row?.1.value()));
        }
        Ok(rows)
    }

    fn newest<T: DeserializeOwned>(
        &self,
        table: Rows<u64>,
        limit: usize,
    ) -> Result<Vec<T>, StoreError> {
        let table = self.db.begin_read()?.open_table(table)?;
        let mut rows = Vec::new();
        for row in table.iter()?.rev().take(limit) {
            rows.extend(decode(row?.1.value()));
        }
        Ok(rows)
    }
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, StoreError> {
    let mut bytes = vec![ROW_VERSION];
    serde_json::to_writer(&mut bytes, value).map_err(|_| StoreError::Encode)?;
    Ok(bytes)
}

/// One unreadable row must not lock the user out of everything else, so it is skipped.
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let value = match bytes.split_first() {
        Some((&ROW_VERSION, json)) => serde_json::from_slice(json).ok(),
        _ => None,
    };
    if value.is_none() {
        tracing::warn!("skipped an unreadable database row");
    }
    value
}

fn room_for_one(
    table: &impl ReadableTableMetadata,
    what: &'static str,
    max: usize,
) -> Result<(), StoreError> {
    if table.len()? < max as u64 {
        Ok(())
    } else {
        Err(StoreError::LimitReached { what, max })
    }
}

fn insert_alias(
    table: &mut Table<'_, &'static str, &'static [u8]>,
    rule: &AliasRule,
) -> Result<(), StoreError> {
    if rule.from.is_empty() || rule.to.is_empty() || rule.from == rule.to {
        return Err(StoreError::InvalidAlias);
    }
    if table.get(rule.from.as_str())?.is_none() {
        room_for_one(table, "aliases", MAX_ALIASES)?;
    }
    table.insert(rule.from.as_str(), encode(rule)?.as_slice())?;
    Ok(())
}

/// Adds a numbered row at the end and removes the oldest rows beyond `keep`.
fn append<T: Serialize>(
    table: &mut Table<'_, u64, &'static [u8]>,
    row: &T,
    keep: usize,
) -> Result<(), StoreError> {
    let next = match table.last()? {
        Some((key, _)) => key.value().saturating_add(1),
        None => 0,
    };
    table.insert(next, encode(row)?.as_slice())?;
    while table.len()? > keep as u64 {
        table.pop_first()?;
    }
    Ok(())
}

fn classify_open(e: DatabaseError) -> OpenFailure {
    match e {
        DatabaseError::DatabaseAlreadyOpen | DatabaseError::LockProtocolMismatch => {
            OpenFailure::Other(StoreError::AlreadyRunning)
        }
        DatabaseError::Storage(e) => classify_storage(e),
        // MixerLink never wrote an older redb format, so the header must be damaged.
        DatabaseError::UpgradeRequired(_) | DatabaseError::RepairAborted => OpenFailure::Damaged,
        e => OpenFailure::Other(StoreError::Database(e.to_string())),
    }
}

fn classify_storage(e: StorageError) -> OpenFailure {
    match e {
        StorageError::Corrupted(_) => OpenFailure::Damaged,
        StorageError::Io(e)
            if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof) =>
        {
            OpenFailure::Damaged
        }
        StorageError::Io(e) => OpenFailure::Other(StoreError::io("open the database")(e)),
        e => OpenFailure::Other(e.into()),
    }
}

fn classify_table(e: TableError) -> OpenFailure {
    match e {
        TableError::Storage(e) => classify_storage(e),
        // A table with our name but another shape.
        _ => OpenFailure::Damaged,
    }
}

macro_rules! from_redb {
    ($($error:ty),*) => { $(
        impl From<$error> for StoreError {
            fn from(e: $error) -> Self {
                Self::Database(e.to_string())
            }
        }
    )* };
}
from_redb!(
    StorageError,
    TableError,
    redb::TransactionError,
    redb::CommitError
);
