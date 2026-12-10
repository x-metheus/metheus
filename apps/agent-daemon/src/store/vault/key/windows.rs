//! Uses one stable Credential Manager entry per Windows daemon account.

use std::marker::PhantomData;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use keyring::Entry;
use ring::rand::{SecureRandom, SystemRandom};
use windows_sys::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{
    CreateMutexExW, MUTEX_MODIFY_STATE, ReleaseMutex, WaitForSingleObject,
};
use zeroize::Zeroizing;

use super::windows_security::{OwnerSecurity, account_sid, wide_string};
use super::{KeyUse, MasterKey, ProtectionError};

const SERVICE: &str = "com.metheus.agent-daemon";
const ACCOUNT: &str = "credential-vault-key";
const TARGET: &str = "com.metheus.agent-daemon.credential-vault-key";
const CREATION_LOCK_TIMEOUT_MS: u32 = 10_000;

pub(super) fn acquire(purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
    let entry = Entry::new_with_target(TARGET, SERVICE, ACCOUNT)
        .map_err(|_| ProtectionError::KeyUnavailable)?;
    acquire_entry(&entry, purpose)
}

fn acquire_entry(entry: &Entry, purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
    if let Some(key) = load(entry)? {
        return Ok(key);
    }
    if matches!(purpose, KeyUse::Existing) {
        return Err(ProtectionError::KeyUnavailable);
    }

    // CredWriteW overwrites existing entries. Daemon Home locks are per home,
    // while this entry is shared by launches under the same Windows account.
    let _creation_lock = CreationLock::acquire()?;
    if let Some(key) = load(entry)? {
        return Ok(key);
    }
    let mut key = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(key.as_mut())
        .map_err(|_| ProtectionError::EncryptionFailed)?;
    entry
        .set_secret(key.as_ref())
        .map_err(|_| ProtectionError::KeyUnavailable)?;
    load(entry)?.ok_or(ProtectionError::KeyUnavailable)
}

fn load(entry: &Entry) -> Result<Option<MasterKey>, ProtectionError> {
    let bytes = match entry.get_secret() {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(_) => return Err(ProtectionError::KeyUnavailable),
    };
    let mut key = Zeroizing::new([0; 32]);
    if bytes.len() != key.len() {
        return Err(ProtectionError::KeyInvalid);
    }
    key.copy_from_slice(&bytes);
    Ok(Some(key))
}

struct CreationLock {
    mutex: OwnedHandle,
    // Windows requires the same thread to acquire and release the mutex.
    thread_bound: PhantomData<*mut ()>,
}

impl CreationLock {
    fn acquire() -> Result<Self, ProtectionError> {
        let sid = account_sid().map_err(|_| ProtectionError::KeyUnavailable)?;
        let security = OwnerSecurity::for_sid(&sid).map_err(|_| ProtectionError::KeyUnavailable)?;
        let attributes = security.attributes();
        let name = wide_string(&format!(r"Global\{TARGET}.{sid}"));
        // SAFETY: Both the terminated name and descriptor outlive the call. A
        // successful call returns a new handle owned by this process.
        let mutex = unsafe {
            CreateMutexExW(
                &attributes,
                name.as_ptr(),
                0,
                SYNCHRONIZE | MUTEX_MODIFY_STATE,
            )
        };
        if mutex.is_null() {
            return Err(ProtectionError::KeyUnavailable);
        }
        // SAFETY: The non-null handle returned by CreateMutexExW is owned here.
        let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
        // SAFETY: The mutex handle stays open while Windows waits on it.
        match unsafe { WaitForSingleObject(mutex.as_raw_handle(), CREATION_LOCK_TIMEOUT_MS) } {
            // After an abandoned lock, the caller still reloads the credential.
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self {
                mutex,
                thread_bound: PhantomData,
            }),
            _ => Err(ProtectionError::KeyUnavailable),
        }
    }
}

impl Drop for CreationLock {
    fn drop(&mut self) {
        // SAFETY: This guard holds the mutex and cannot move to another thread.
        unsafe { ReleaseMutex(self.mutex.as_raw_handle()) };
    }
}

#[cfg(test)]
mod tests;
