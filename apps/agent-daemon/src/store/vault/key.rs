//! Selects one Vault key source for this daemon start.

#[cfg(target_os = "macos")]
mod export;
mod external_file;
#[cfg(target_os = "macos")]
mod macos;

use std::path::Path;

use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
pub(crate) use self::export::export_native_key;
use self::external_file::ExternalKeyFile;
use super::ProtectionError;

pub(crate) type MasterKey = Zeroizing<[u8; 32]>;

/// The Vault chooses when a writable source may create its initial key.
#[derive(Clone, Copy)]
pub(super) enum KeyUse {
    Existing,
    FirstWrite,
}

#[derive(Clone)]
pub(crate) enum KeySource {
    Explicit(Result<ExternalKeyFile, ProtectionError>),
    #[cfg(target_os = "macos")]
    Macos,
    #[cfg(any(test, not(target_os = "macos")))]
    Unavailable,
    #[cfg(test)]
    Fixture,
}

impl KeySource {
    /// Resolve an explicit override before considering a platform default.
    pub(crate) fn select(daemon_home: &Path, explicit: Option<&Path>) -> Self {
        match explicit {
            Some(path) => Self::Explicit(ExternalKeyFile::select(daemon_home, path)),
            #[cfg(target_os = "macos")]
            None => Self::Macos,
            #[cfg(not(target_os = "macos"))]
            None => Self::Unavailable,
        }
    }

    /// Only confirmed absence may permit a writable source to create a key.
    pub(super) fn acquire(&self, purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
        match (self, purpose) {
            (Self::Explicit(source), _) => source.as_ref().map_err(|error| *error)?.load(),
            #[cfg(target_os = "macos")]
            (Self::Macos, purpose) => macos::acquire(purpose),
            #[cfg(any(test, not(target_os = "macos")))]
            (Self::Unavailable, _) => Err(ProtectionError::KeyUnavailable),
            #[cfg(test)]
            (Self::Fixture, _) => Ok(Zeroizing::new([0x73; 32])),
        }
    }
}
