//! The ML-KEM-768 exchange each handshake runs beside X25519. Its secret fills
//! a Noise PSK slot, so a recording of the link stays sealed until both
//! X25519 and ML-KEM fall.

use aws_lc_rs::kem::{AlgorithmId, Ciphertext, DecapsulationKey, EncapsulationKey, ML_KEM_768};
use ring::{digest, hkdf};
use zeroize::Zeroizing;

use crate::{LinkError, Result};

pub(crate) const ENCAPSULATION_KEY_LEN: usize = 1184;
pub(crate) const CIPHERTEXT_LEN: usize = 1088;
pub(crate) const KEM_PSK_SLOT: usize = 2;
pub(crate) const INVALID_KEY_SHARE: &str = "invalid key share";
const KEM_PSK_SALT: &[u8] = b"caudra-link-v1/ml-kem-768";
const KEM_PSK_LEN: usize = 32;

pub(crate) type KemPsk = Zeroizing<[u8; KEM_PSK_LEN]>;

/// The initiator's half: a fresh key pair whose public half goes to the responder.
pub(crate) struct Offer {
    key: DecapsulationKey<AlgorithmId>,
    share: Vec<u8>,
}

impl Offer {
    pub(crate) fn new() -> Result<Self> {
        let key = DecapsulationKey::generate(&ML_KEM_768).map_err(|_| LinkError::Authentication)?;
        let share = key
            .encapsulation_key()
            .and_then(|public| public.key_bytes())
            .map_err(|_| LinkError::Authentication)?
            .as_ref()
            .to_vec();
        Ok(Self { key, share })
    }

    pub(crate) fn share(&self) -> &[u8] {
        &self.share
    }

    pub(crate) fn accept(self, ciphertext: &[u8]) -> Result<KemPsk> {
        expect_len(ciphertext, CIPHERTEXT_LEN)?;
        let secret = self
            .key
            .decapsulate(Ciphertext::from(ciphertext))
            .map_err(|_| LinkError::Authentication)?;
        let psk = kem_psk(secret.as_ref(), &self.share, ciphertext)?;
        #[cfg(test)]
        tests::accepted(&self.share, &psk);
        Ok(psk)
    }
}

/// The responder's half: the ciphertext to send back and the secret both sides now hold.
pub(crate) fn answer(share: &[u8]) -> Result<(Vec<u8>, KemPsk)> {
    expect_len(share, ENCAPSULATION_KEY_LEN)?;
    let (ciphertext, secret) = EncapsulationKey::new(&ML_KEM_768, share)
        .ok()
        .and_then(|key| key.encapsulate().ok())
        .ok_or(LinkError::Protocol(INVALID_KEY_SHARE))?;
    let psk = kem_psk(secret.as_ref(), share, ciphertext.as_ref())?;
    Ok((ciphertext.as_ref().to_vec(), psk))
}

fn expect_len(bytes: &[u8], length: usize) -> Result<()> {
    if bytes.len() == length {
        Ok(())
    } else {
        Err(LinkError::Protocol(INVALID_KEY_SHARE))
    }
}

fn kem_psk(secret: &[u8], share: &[u8], ciphertext: &[u8]) -> Result<KemPsk> {
    let share = digest::digest(&digest::SHA256, share);
    let ciphertext = digest::digest(&digest::SHA256, ciphertext);
    let mut psk = Zeroizing::new([0; KEM_PSK_LEN]);
    hkdf::Salt::new(hkdf::HKDF_SHA256, KEM_PSK_SALT)
        .extract(secret)
        .expand(&[share.as_ref(), ciphertext.as_ref()], hkdf::HKDF_SHA256)
        .and_then(|okm| okm.fill(psk.as_mut_slice()))
        .map_err(|_| LinkError::Authentication)?;
    Ok(psk)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use test_case::test_case;

    use super::*;

    type Accepted = (Vec<u8>, [u8; KEM_PSK_LEN]);

    static ACCEPTED: Mutex<Vec<Accepted>> = Mutex::new(Vec::new());

    pub(super) fn accepted(share: &[u8], psk: &KemPsk) {
        ACCEPTED.lock().unwrap().push((share.to_vec(), **psk));
    }

    /// The secret an initiator derived for the offer whose public half was `share`.
    pub(crate) fn psk_for(share: &[u8]) -> Option<[u8; KEM_PSK_LEN]> {
        ACCEPTED
            .lock()
            .unwrap()
            .iter()
            .find(|(accepted, _)| accepted == share)
            .map(|(_, psk)| *psk)
    }

    #[test]
    fn both_sides_derive_the_same_secret() {
        let offer = Offer::new().unwrap();
        let share = offer.share().to_vec();
        let (ciphertext, answered) = answer(&share).unwrap();

        let accepted = offer.accept(&ciphertext).unwrap();

        assert_eq!(share.len(), ENCAPSULATION_KEY_LEN);
        assert_eq!(ciphertext.len(), CIPHERTEXT_LEN);
        assert_eq!(*accepted, *answered);
    }

    #[test]
    fn a_changed_ciphertext_yields_another_secret() {
        let offer = Offer::new().unwrap();
        let (mut ciphertext, answered) = answer(offer.share()).unwrap();
        ciphertext[0] ^= 1;

        assert_ne!(*offer.accept(&ciphertext).unwrap(), *answered);
    }

    #[test_case(0 ; "secret")]
    #[test_case(1 ; "share")]
    #[test_case(2 ; "ciphertext")]
    fn the_secret_depends_on_every_input(changed: usize) {
        let mut inputs = [[1; KEM_PSK_LEN], [2; KEM_PSK_LEN], [3; KEM_PSK_LEN]];
        let original = kem_psk(&inputs[0], &inputs[1], &inputs[2]).unwrap();
        inputs[changed][0] ^= 1;

        let derived = kem_psk(&inputs[0], &inputs[1], &inputs[2]).unwrap();

        assert_ne!(*derived, *original);
    }

    #[test_case(0 ; "empty")]
    #[test_case(ENCAPSULATION_KEY_LEN - 1 ; "short")]
    #[test_case(ENCAPSULATION_KEY_LEN + 1 ; "long")]
    fn a_share_of_the_wrong_length_is_refused(length: usize) {
        let refused = answer(&vec![0; length]).unwrap_err();

        assert!(matches!(refused, LinkError::Protocol(INVALID_KEY_SHARE)));
    }

    #[test]
    fn a_share_outside_the_field_is_refused() {
        let refused = answer(&[u8::MAX; ENCAPSULATION_KEY_LEN]).unwrap_err();

        assert!(matches!(refused, LinkError::Protocol(INVALID_KEY_SHARE)));
    }

    #[test_case(0 ; "empty")]
    #[test_case(CIPHERTEXT_LEN - 1 ; "short")]
    #[test_case(CIPHERTEXT_LEN + 1 ; "long")]
    fn a_ciphertext_of_the_wrong_length_is_refused(length: usize) {
        let refused = Offer::new().unwrap().accept(&vec![0; length]).unwrap_err();

        assert!(matches!(refused, LinkError::Protocol(INVALID_KEY_SHARE)));
    }
}
