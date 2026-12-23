use mixerlink_store::StoreError;
use thiserror::Error;

/// Why the engine could not start. The messages are written for the user.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AppError {
    #[error("MixerLink is already running with this data folder. Close the other window first.")]
    AlreadyRunning,
    /// The rejected value is left out, because it could be a private path.
    #[error("the environment variable {name} is not valid: {problem}")]
    Environment {
        name: &'static str,
        problem: &'static str,
    },
    #[error(transparent)]
    Storage(StoreError),
    #[error("a secure device key could not be created")]
    DeviceKey,
    #[error("Windows did not let MixerLink start its background work ({0})")]
    Runtime(std::io::ErrorKind),
}

impl From<StoreError> for AppError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::AlreadyRunning => Self::AlreadyRunning,
            other => Self::Storage(other),
        }
    }
}
