//! Registration challenges: a new device key proves work on a nonce the authority sealed for its
//! location, which only one registration may spend before it expires.

use std::time::Duration;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use caudra_connect::{
    PublicKey,
    api::{RegistrationChallenge, RegistrationWork},
    work::{self, MAX_NONCE_CHARS},
};
use ring::digest::SHA256_OUTPUT_LEN;
use thiserror::Error;

use crate::{
    registry::WorkNonce,
    secret::{Secret, SecretError, random_bytes},
};

/// The zero bits a new device's work needs unless the operator sets another number: about 2 s
/// on average for one core with SHA extensions, and tens of seconds without them.
pub const DEFAULT_REGISTRATION_WORK_BITS: u8 = 24;
/// How long a challenge's nonce may be spent.
pub const CHALLENGE_VALIDITY: Duration = Duration::from_secs(10 * 60);
const RANDOM_BYTES: usize = 16;
const EXPIRY_BYTES: usize = size_of::<u64>();
const PAYLOAD_BYTES: usize = RANDOM_BYTES + EXPIRY_BYTES;
const SEALED_BYTES: usize = PAYLOAD_BYTES + SHA256_OUTPUT_LEN;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WorkError {
    #[error("a new device key must carry proof of work; fetch a challenge and solve it")]
    Required,
    #[error(
        "the work's nonce is unknown, expired or used, or the work is too little; fetch a new challenge"
    )]
    Invalid,
}

/// A fresh challenge for `location`: random bytes and an expiry, sealed with `key`.
pub fn challenge(
    key: &Secret,
    location: &str,
    bits: u8,
    now: u64,
) -> Result<RegistrationChallenge, SecretError> {
    let expires = now.saturating_add(CHALLENGE_VALIDITY.as_secs());
    let mut sealed = Vec::with_capacity(SEALED_BYTES);
    sealed.extend_from_slice(&random_bytes::<RANDOM_BYTES>()?);
    sealed.extend_from_slice(&expires.to_be_bytes());
    let tag = key.sign(&sealed_input(&sealed, location));
    sealed.extend_from_slice(tag.as_ref());
    Ok(RegistrationChallenge {
        nonce: BASE64_URL_SAFE_NO_PAD.encode(sealed),
        bits,
        expires,
    })
}

/// The nonce `work` spends, once it proves `bits` of work for `public_key` on a nonce `key`
/// sealed for `location` that has not expired at `now`. Whether it was spent before, only the
/// registry knows.
pub fn check(
    key: &Secret,
    location: &str,
    work: Option<&RegistrationWork>,
    public_key: &PublicKey,
    bits: u8,
    now: u64,
) -> Result<WorkNonce, WorkError> {
    let work = work.ok_or(WorkError::Required)?;
    if work.nonce.len() > MAX_NONCE_CHARS {
        return Err(WorkError::Invalid);
    }
    let sealed = BASE64_URL_SAFE_NO_PAD
        .decode(&work.nonce)
        .ok()
        .filter(|sealed| sealed.len() == SEALED_BYTES)
        .ok_or(WorkError::Invalid)?;
    let (payload, tag) = sealed.split_at(PAYLOAD_BYTES);
    if !key.verify(&sealed_input(payload, location), tag) {
        return Err(WorkError::Invalid);
    }
    let expiry: [u8; EXPIRY_BYTES] = payload[RANDOM_BYTES..]
        .try_into()
        .map_err(|_| WorkError::Invalid)?;
    let expires = u64::from_be_bytes(expiry);
    if expires <= now || !work::verify(&work.nonce, public_key, work.counter, bits) {
        return Err(WorkError::Invalid);
    }
    Ok(WorkNonce {
        nonce: work.nonce.clone(),
        expires,
    })
}

/// What the seal covers: the payload and the location it is for, so a nonce one location's
/// relay fetched is no good at another's.
fn sealed_input(payload: &[u8], location: &str) -> Vec<u8> {
    [payload, location.as_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use std::{iter, sync::atomic::AtomicBool};

    use caudra_connect::{DeviceKey, api::RegistrationWork, work};
    use test_case::test_case;

    use super::{CHALLENGE_VALIDITY, WorkError, challenge, check};
    use crate::secret::Secret;

    const BITS: u8 = 8;
    const EU: &str = "eu";
    const US: &str = "us";
    const NOW: u64 = 1_700_000_000;

    fn solved(nonce: &str, key: &DeviceKey, bits: u8) -> RegistrationWork {
        let counter = work::solve(nonce, &key.public_key(), bits, &AtomicBool::new(false)).unwrap();
        RegistrationWork {
            nonce: nonce.to_owned(),
            counter,
        }
    }

    #[test]
    fn solved_work_spends_its_nonce_until_it_expires() {
        let seal = Secret::random().unwrap();
        let key = DeviceKey::generate().unwrap();
        let issued = challenge(&seal, EU, BITS, NOW).unwrap();
        assert_eq!(issued.expires, NOW + CHALLENGE_VALIDITY.as_secs());
        let work = solved(&issued.nonce, &key, BITS);
        let spent = check(&seal, EU, Some(&work), &key.public_key(), BITS, NOW).unwrap();
        assert_eq!((spent.nonce, spent.expires), (issued.nonce, issued.expires));
        assert_eq!(
            check(
                &seal,
                EU,
                Some(&work),
                &key.public_key(),
                BITS,
                issued.expires
            ),
            Err(WorkError::Invalid)
        );
    }

    #[derive(Debug, Clone, Copy)]
    enum Mismatch {
        Key,
        Location,
        Bits,
    }

    #[test_case(Mismatch::Key ; "another_key")]
    #[test_case(Mismatch::Location ; "another_location")]
    #[test_case(Mismatch::Bits ; "too_little_work")]
    fn work_proves_nothing_beyond_its_key_location_and_bits(mismatch: Mismatch) {
        let seal = Secret::random().unwrap();
        let key = DeviceKey::generate().unwrap();
        let issued = challenge(&seal, EU, BITS, NOW).unwrap();
        let work = solved(&issued.nonce, &key, BITS);
        let carried = (BITS..=work::MAX_WORK_BITS)
            .take_while(|&bits| work::verify(&work.nonce, &key.public_key(), work.counter, bits))
            .last()
            .unwrap();
        let (public_key, location, bits) = match mismatch {
            Mismatch::Key => {
                let other = iter::repeat_with(|| DeviceKey::generate().unwrap().public_key())
                    .find(|other| !work::verify(&work.nonce, other, work.counter, BITS))
                    .unwrap();
                (other, EU, BITS)
            }
            Mismatch::Location => (key.public_key(), US, BITS),
            Mismatch::Bits => (key.public_key(), EU, carried + 1),
        };
        assert_eq!(
            check(&seal, location, Some(&work), &public_key, bits, NOW),
            Err(WorkError::Invalid)
        );
    }

    #[test]
    fn a_nonce_sealed_by_another_key_or_forged_is_invalid() {
        let key = DeviceKey::generate().unwrap();
        let issued = challenge(&Secret::random().unwrap(), EU, BITS, NOW).unwrap();
        let work = solved(&issued.nonce, &key, BITS);
        let seal = Secret::random().unwrap();
        assert_eq!(
            check(&seal, EU, Some(&work), &key.public_key(), BITS, NOW),
            Err(WorkError::Invalid)
        );
        let forged = solved("forged", &key, BITS);
        assert_eq!(
            check(&seal, EU, Some(&forged), &key.public_key(), BITS, NOW),
            Err(WorkError::Invalid)
        );
    }

    #[test]
    fn missing_work_is_required() {
        let key = DeviceKey::generate().unwrap();
        assert_eq!(
            check(
                &Secret::random().unwrap(),
                EU,
                None,
                &key.public_key(),
                BITS,
                NOW
            ),
            Err(WorkError::Required)
        );
    }
}
