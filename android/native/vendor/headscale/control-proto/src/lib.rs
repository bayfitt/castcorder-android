//! The canonical envelope is postcard((version, purpose, value)) || Ed25519 signature.
//! Each room message purpose has a separate signing domain.
#![no_std]
extern crate alloc;
use alloc::vec::Vec;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{de::DeserializeOwned, Serialize};
pub type Key = [u8; 32];
pub const MAX_FRAME: usize = 2048;

pub mod punch;
pub mod room;
pub mod stun;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Format,
    Signature,
    Identity,
    Expired,
}

pub fn public(seed: &Key) -> Key {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

pub trait Message: Serialize + DeserializeOwned {
    const PURPOSE: u8;
    fn sign(&self, seed: &Key) -> Result<Vec<u8>, Error> {
        let mut bytes =
            postcard::to_allocvec(&(*b"PRC1", Self::PURPOSE, self)).map_err(|_| Error::Format)?;
        let sig = SigningKey::from_bytes(seed).sign(&bytes);
        bytes.extend_from_slice(&sig.to_bytes());
        if bytes.len() > MAX_FRAME {
            return Err(Error::Format);
        }
        Ok(bytes)
    }
    fn verify(data: &[u8], signer: &Key) -> Result<Self, Error> {
        decode_envelope(data, signer, authenticate)
    }
}

fn authenticate(body: &[u8], signature: &[u8], signer: &Key) -> Result<(), Error> {
    let pk = VerifyingKey::from_bytes(signer).map_err(|_| Error::Signature)?;
    let signature = Signature::from_slice(signature).map_err(|_| Error::Signature)?;
    pk.verify_strict(body, &signature)
        .map_err(|_| Error::Signature)
}

// Private so production callers cannot select another verification policy.
fn decode_envelope<M: Message>(
    data: &[u8],
    signer: &Key,
    check: impl FnOnce(&[u8], &[u8], &Key) -> Result<(), Error>,
) -> Result<M, Error> {
    if !(69..=MAX_FRAME).contains(&data.len()) {
        return Err(Error::Format);
    }
    let (body, signature) = data.split_at(data.len() - 64);
    check(body, signature, signer)?;
    let ((magic, kind, m), rest) =
        postcard::take_from_bytes::<([u8; 4], u8, M)>(body).map_err(|_| Error::Format)?;
    if magic != *b"PRC1" || kind != M::PURPOSE || !rest.is_empty() {
        return Err(Error::Format);
    }
    Ok(m)
}
