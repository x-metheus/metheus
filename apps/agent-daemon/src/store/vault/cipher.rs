use ring::aead::{self, AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

use super::ProtectionError;
use super::key::{KeySource, KeyUse, MasterKey};

const VERSION: u8 = 1;
const HEADER_LEN: usize = 1 + aead::NONCE_LEN;

pub(super) struct FieldCipher(LessSafeKey);

impl FieldCipher {
    pub(super) fn existing<'a>(
        cipher: &'a mut Option<Result<Self, ProtectionError>>,
        source: &KeySource,
    ) -> Result<&'a Self, ProtectionError> {
        cipher
            .get_or_insert_with(|| Self::new(&source.acquire(KeyUse::Existing)?))
            .as_ref()
            .map_err(|error| *error)
    }

    pub(super) fn new(key: &MasterKey) -> Result<Self, ProtectionError> {
        let key =
            UnboundKey::new(&AES_256_GCM, &key[..]).map_err(|_| ProtectionError::KeyInvalid)?;
        Ok(Self(LessSafeKey::new(key)))
    }

    pub(super) fn seal(
        &self,
        handle: &str,
        name: &str,
        value: &str,
    ) -> Result<Vec<u8>, ProtectionError> {
        let mut nonce = [0; aead::NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| ProtectionError::EncryptionFailed)?;
        let mut body = Zeroizing::new(Vec::with_capacity(value.len() + AES_256_GCM.tag_len()));
        body.extend_from_slice(value.as_bytes());
        self.0
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                associated_data(handle, name),
                &mut *body,
            )
            .map_err(|_| ProtectionError::EncryptionFailed)?;
        let mut envelope = Vec::with_capacity(HEADER_LEN + body.len());
        envelope.push(VERSION);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&body);
        Ok(envelope)
    }

    pub(super) fn open(
        &self,
        handle: &str,
        name: &str,
        envelope: &[u8],
    ) -> Result<Zeroizing<String>, ProtectionError> {
        let (header, ciphertext) = envelope
            .split_at_checked(HEADER_LEN)
            .ok_or(ProtectionError::CiphertextUnreadable)?;
        if header[0] != VERSION || ciphertext.len() < AES_256_GCM.tag_len() {
            return Err(ProtectionError::CiphertextUnreadable);
        }
        let nonce = Nonce::try_assume_unique_for_key(&header[1..])
            .map_err(|_| ProtectionError::CiphertextUnreadable)?;
        let mut buffer = Zeroizing::new(ciphertext.to_vec());
        let plaintext = self
            .0
            .open_in_place(nonce, associated_data(handle, name), &mut buffer)
            .map_err(|_| ProtectionError::CiphertextUnreadable)?;
        let plaintext =
            std::str::from_utf8(plaintext).map_err(|_| ProtectionError::CiphertextUnreadable)?;
        Ok(Zeroizing::new(plaintext.to_owned()))
    }
}

fn associated_data(handle: &str, name: &str) -> Aad<Vec<u8>> {
    let mut bytes = vec![VERSION];
    for part in [handle, name] {
        bytes.extend_from_slice(&(part.len() as u64).to_be_bytes());
        bytes.extend_from_slice(part.as_bytes());
    }
    Aad::from(bytes)
}
