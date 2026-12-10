//! The default Keychain item for the daemon account's Credential Vault.

use std::sync::Mutex;

use core_foundation::base::TCFType as _;
use keyring::Entry;
use ring::rand::{SecureRandom as _, SystemRandom};
use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
use security_framework_sys::base::{SecKeychainRef, errSecDuplicateItem, errSecSuccess};
use security_framework_sys::keychain::SecKeychainSetUserInteractionAllowed;

use super::{KeyUse, MasterKey, ProtectionError, decode_native_key};

const SERVICE: &str = "com.metheus.agent-daemon";
const ACCOUNT: &str = "credential-vault-key";
static KEYCHAIN_NONINTERACTIVE: Mutex<bool> = Mutex::new(false);

pub(super) fn acquire(purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
    with_noninteractive_keychain(
        &KEYCHAIN_NONINTERACTIVE,
        || {
            // SAFETY: This Security framework function takes a Boolean by value.
            unsafe { SecKeychainSetUserInteractionAllowed(0) }
        },
        || acquire_key(purpose),
    )
}

fn with_noninteractive_keychain(
    initialized: &Mutex<bool>,
    disable_interaction: impl FnOnce() -> i32,
    operation: impl FnOnce() -> Result<MasterKey, ProtectionError>,
) -> Result<MasterKey, ProtectionError> {
    {
        // The setting is process-wide. Serialize setup and publish only success.
        let mut initialized = initialized
            .lock()
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        if !*initialized {
            if disable_interaction() != errSecSuccess {
                return Err(ProtectionError::KeyUnavailable);
            }
            *initialized = true;
        }
    }
    operation()
}

fn acquire_key(purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
    let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)
        .map_err(|_| ProtectionError::KeyUnavailable)?;
    let entry = Entry::new(SERVICE, ACCOUNT).map_err(|_| ProtectionError::KeyUnavailable)?;
    acquire_from(
        purpose,
        || read_key(entry.get_secret(), || require_unlocked_keychain(&keychain)),
        |key| match keychain.add_generic_password(SERVICE, ACCOUNT, key.as_ref()) {
            Ok(()) => Ok(Insertion::Created),
            Err(error) if error.code() == errSecDuplicateItem => Ok(Insertion::Existing),
            Err(_) => Err(ProtectionError::KeyUnavailable),
        },
    )
}

fn read_key(
    result: keyring::Result<Vec<u8>>,
    confirm_access: impl FnOnce() -> Result<(), ProtectionError>,
) -> Result<Option<MasterKey>, ProtectionError> {
    match result {
        Ok(bytes) => decode_native_key(bytes).map(Some),
        Err(keyring::Error::NoEntry) => {
            confirm_access()?;
            Ok(None)
        }
        Err(_) => Err(ProtectionError::KeyUnavailable),
    }
}

fn require_unlocked_keychain(keychain: &SecKeychain) -> Result<(), ProtectionError> {
    const UNLOCKED_AND_READABLE: u32 = 1 | 2;

    unsafe extern "C" {
        fn SecKeychainGetStatus(keychain: SecKeychainRef, status: *mut u32) -> i32;
    }

    let mut status = 0;
    // SAFETY: The Security framework receives a live Keychain reference and writable UInt32.
    let code = unsafe { SecKeychainGetStatus(keychain.as_concrete_TypeRef(), &mut status) };
    if code == errSecSuccess && status & UNLOCKED_AND_READABLE == UNLOCKED_AND_READABLE {
        Ok(())
    } else {
        Err(ProtectionError::KeyUnavailable)
    }
}

enum Insertion {
    Created,
    Existing,
}

fn acquire_from(
    purpose: KeyUse,
    mut load: impl FnMut() -> Result<Option<MasterKey>, ProtectionError>,
    insert: impl FnOnce(&MasterKey) -> Result<Insertion, ProtectionError>,
) -> Result<MasterKey, ProtectionError> {
    match (load()?, purpose) {
        (Some(key), _) => Ok(key),
        (None, KeyUse::Existing) => Err(ProtectionError::KeyUnavailable),
        (None, KeyUse::FirstWrite) => {
            let mut key = MasterKey::new([0; 32]);
            SystemRandom::new()
                .fill(key.as_mut())
                .map_err(|_| ProtectionError::EncryptionFailed)?;
            match insert(&key)? {
                Insertion::Created => Ok(key),
                Insertion::Existing => load()?.ok_or(ProtectionError::KeyUnavailable),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use security_framework_sys::base::errSecIO;

    use super::*;

    #[test]
    fn transient_noninteractive_setup_failure_allows_retry() {
        let initialized = Mutex::new(false);
        let result = with_noninteractive_keychain(
            &initialized,
            || errSecIO,
            || panic!("failed setup must prevent Keychain access"),
        );
        assert!(matches!(result, Err(ProtectionError::KeyUnavailable)));

        let original = [0x7a; 32];
        let key = with_noninteractive_keychain(
            &initialized,
            || errSecSuccess,
            || Ok(MasterKey::new(original)),
        )
        .expect("the same process should retry setup and read the key");
        assert_eq!(key.as_ref(), &original);

        let key = with_noninteractive_keychain(
            &initialized,
            || panic!("successful setup should be reused"),
            || Ok(MasterKey::new(original)),
        )
        .unwrap();
        assert_eq!(key.as_ref(), &original);
    }

    #[test]
    fn inaccessible_keychain_cannot_create_a_key() {
        let result = acquire_from(
            KeyUse::FirstWrite,
            || {
                read_key(Err(keyring::Error::NoEntry), || {
                    Err(ProtectionError::KeyUnavailable)
                })
            },
            |_| panic!("an inaccessible Keychain cannot accept a replacement key"),
        );
        assert!(matches!(result, Err(ProtectionError::KeyUnavailable)));
    }

    #[test]
    fn missing_key_cannot_be_created_when_reading_existing_ciphertext() {
        let result = acquire_from(
            KeyUse::Existing,
            || read_key(Err(keyring::Error::NoEntry), || Ok(())),
            |_| panic!("reads and exports must never create a key"),
        );
        assert!(matches!(result, Err(ProtectionError::KeyUnavailable)));
    }

    #[test]
    fn competing_first_writes_use_the_original_keychain_item() {
        let original = [0x7a; 32];
        let mut reads = [None, Some(MasterKey::new(original))].into_iter();
        let key = acquire_from(
            KeyUse::FirstWrite,
            || {
                Ok(reads
                    .next()
                    .expect("lookup should be retried after a duplicate"))
            },
            |_| Ok(Insertion::Existing),
        )
        .unwrap();
        assert_eq!(key.as_ref(), &original);
    }

    #[test]
    fn first_write_reuses_the_bytes_that_were_persisted() {
        let mut persisted = None;
        let key = acquire_from(
            KeyUse::FirstWrite,
            || Ok(None),
            |key| {
                persisted = Some(key.clone());
                Ok(Insertion::Created)
            },
        )
        .unwrap();
        assert_eq!(key.as_ref(), persisted.unwrap().as_ref());
    }
}
