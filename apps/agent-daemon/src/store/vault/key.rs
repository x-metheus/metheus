//! Selects one Vault key source for this daemon start.

mod external_file;

use std::path::Path;

use zeroize::Zeroizing;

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
    Unavailable,
    #[cfg(test)]
    Fixture,
}

impl KeySource {
    /// Resolve an explicit override before considering a platform default.
    pub(crate) fn select(daemon_home: &Path, explicit: Option<&Path>) -> Self {
        match explicit {
            Some(path) => Self::Explicit(ExternalKeyFile::select(daemon_home, path)),
            None => Self::Unavailable,
        }
    }

    /// Only confirmed absence may permit a writable source to create a key.
    pub(super) fn acquire(&self, purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
        match (self, purpose) {
            (Self::Explicit(source), _) => source.as_ref().map_err(|error| *error)?.load(),
            (Self::Unavailable, _) => Err(ProtectionError::KeyUnavailable),
            #[cfg(test)]
            (Self::Fixture, _) => Ok(Zeroizing::new([0x73; 32])),
        }
    }
}
