use crate::{StoreError, fsutil};
use std::path::{Path, PathBuf};

/// Where MixerLink keeps its files: `%LOCALAPPDATA%\MixerLink`. Windows lets only this
/// user (and administrators) read that folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub database: PathBuf,
    pub identity: PathBuf,
    pub backups: PathBuf,
    pub logs: PathBuf,
}

impl DataDirs {
    /// `root` replaces the standard folder (tests, portable use). Creates nothing.
    pub fn locate(root: Option<&Path>) -> Result<Self, StoreError> {
        let root = match root {
            Some(path) => path.to_path_buf(),
            None => directories::BaseDirs::new()
                .ok_or(StoreError::NoDataFolder)?
                .data_local_dir()
                .join("MixerLink"),
        };
        if !fsutil::is_local_absolute(&root) {
            return Err(StoreError::NotLocalPath);
        }
        Ok(Self {
            config_file: root.join("config.toml"),
            database: root.join("mixerlink.redb"),
            identity: root.join("device.key"),
            backups: root.join("backups"),
            logs: root.join("logs"),
            root,
        })
    }

    /// Creates the folders that are missing.
    pub fn create(&self) -> Result<(), StoreError> {
        for dir in [&self.root, &self.backups, &self.logs] {
            std::fs::create_dir_all(dir).map_err(StoreError::io("create the data folder"))?;
        }
        Ok(())
    }
}
