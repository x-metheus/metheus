use std::io;
use std::sync::Barrier;
use std::thread;

use super::*;

fn mock_entry() -> Entry {
    Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()))
}

#[test]
fn existing_key_use_never_creates_a_missing_key() {
    let entry = mock_entry();
    assert!(matches!(
        acquire_entry(&entry, KeyUse::Existing),
        Err(ProtectionError::KeyUnavailable)
    ));
    assert!(matches!(entry.get_secret(), Err(keyring::Error::NoEntry)));
}

#[test]
fn first_write_never_replaces_an_inaccessible_or_invalid_key() {
    let entry = mock_entry();
    let credential = entry
        .get_credential()
        .downcast_ref::<keyring::mock::MockCredential>()
        .expect("mock credential");
    credential.set_error(keyring::Error::NoStorageAccess(Box::new(io::Error::other(
        "test store unavailable",
    ))));
    assert!(matches!(
        acquire_entry(&entry, KeyUse::FirstWrite),
        Err(ProtectionError::KeyUnavailable)
    ));
    assert!(matches!(entry.get_secret(), Err(keyring::Error::NoEntry)));

    entry
        .set_secret(b"invalid key")
        .expect("seed malformed key");
    assert!(matches!(
        acquire_entry(&entry, KeyUse::FirstWrite),
        Err(ProtectionError::KeyInvalid)
    ));
    assert!(entry.get_secret().expect("read mock credential") == b"invalid key");
}

#[test]
fn concurrent_first_writes_reuse_the_same_key() {
    let entry = mock_entry();
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let first = scope.spawn(|| {
            start.wait();
            acquire_entry(&entry, KeyUse::FirstWrite).expect("first writer")
        });
        start.wait();
        let second = acquire_entry(&entry, KeyUse::FirstWrite).expect("second writer");
        assert!(*first.join().expect("join first writer") == *second);
        assert!(*acquire_entry(&entry, KeyUse::Existing).expect("read persisted key") == *second);
    });
}
