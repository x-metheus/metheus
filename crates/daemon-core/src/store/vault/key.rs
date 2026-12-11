//! Selects one Vault key source for this daemon start.

#[cfg(any(target_os = "macos", windows))]
mod export;
mod external_file;
#[cfg(target_os = "linux")]
mod linux_file;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod publication;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_file;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_security;

use std::path::Path;

use zeroize::Zeroizing;

#[cfg(any(target_os = "macos", windows))]
pub use self::export::export_native_key;
use self::external_file::ExternalKeyFile;
use super::ProtectionError;

pub(crate) type MasterKey = Zeroizing<[u8; 32]>;

#[cfg(any(target_os = "macos", windows))]
fn decode_native_key(bytes: Vec<u8>) -> Result<MasterKey, ProtectionError> {
    let bytes = Zeroizing::new(bytes);
    let mut key = MasterKey::new([0; 32]);
    if bytes.len() != key.len() {
        return Err(ProtectionError::KeyInvalid);
    }
    key.copy_from_slice(&bytes);
    Ok(key)
}

/// The Vault chooses when a writable source may create its initial key.
#[derive(Clone, Copy)]
pub enum KeyUse {
    Existing,
    FirstWrite,
}

#[cfg(test)]
type TestLoader = dyn Fn(KeyUse) -> Result<MasterKey, ProtectionError> + Send + Sync;

#[derive(Clone)]
pub enum KeySource {
    Explicit(Result<ExternalKeyFile, ProtectionError>),
    #[cfg(target_os = "linux")]
    Linux(Result<linux_file::LinuxKeyFile, ProtectionError>),
    #[cfg(target_os = "macos")]
    Macos,
    #[cfg(windows)]
    Windows,
    #[cfg(any(
        test,
        feature = "test-util",
        not(any(target_os = "linux", target_os = "macos", windows))
    ))]
    Unavailable,
    #[cfg(any(test, feature = "test-util"))]
    Fixture,
    #[cfg(test)]
    Test(std::sync::Arc<TestLoader>),
}

impl KeySource {
    /// Resolve an explicit override before considering a platform default.
    pub fn select(daemon_home: &Path, explicit: Option<&Path>) -> Self {
        match explicit {
            Some(path) => Self::Explicit(ExternalKeyFile::select(daemon_home, path)),
            #[cfg(target_os = "linux")]
            None => Self::Linux(linux_file::LinuxKeyFile::select(daemon_home)),
            #[cfg(target_os = "macos")]
            None => Self::Macos,
            #[cfg(windows)]
            None => Self::Windows,
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            None => Self::Unavailable,
        }
    }

    /// Only confirmed absence may permit a writable source to create a key.
    pub(super) fn acquire(&self, purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
        match (self, purpose) {
            (Self::Explicit(source), _) => source.as_ref().map_err(|error| *error)?.load(),
            #[cfg(target_os = "linux")]
            (Self::Linux(source), purpose) => {
                source.as_ref().map_err(|error| *error)?.acquire(purpose)
            }
            #[cfg(target_os = "macos")]
            (Self::Macos, purpose) => macos::acquire(purpose),
            #[cfg(windows)]
            (Self::Windows, purpose) => windows::acquire(purpose),
            #[cfg(any(
                test,
                feature = "test-util",
                not(any(target_os = "linux", target_os = "macos", windows))
            ))]
            (Self::Unavailable, _) => Err(ProtectionError::KeyUnavailable),
            #[cfg(any(test, feature = "test-util"))]
            (Self::Fixture, _) => Ok(Zeroizing::new([0x73; 32])),
            #[cfg(test)]
            (Self::Test(load), purpose) => load(purpose),
        }
    }
}
