//! RFC 8291 message encryption in the RFC 8188 `aes128gcm` content coding:
//! one record, sealed with a key and nonce derived from an ECDH secret
//! between a fresh sender key and the subscription's key.

use ring::aead::{AES_128_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::hmac::{self, Context, HMAC_SHA256, Tag};
use ring::rand::{SecureRandom, SystemRandom};

use super::PushError;

pub(super) const PUBLIC_KEY_BYTES: usize = 65;
pub(super) const AUTH_BYTES: usize = 16;
const SALT_BYTES: usize = 16;
const CEK_BYTES: usize = 16;
const TAG_BYTES: usize = 16;
const RECORD_SIZE: u32 = 4096;
const KEY_ID_BYTES: u8 = PUBLIC_KEY_BYTES as u8;
const HEADER_BYTES: usize = SALT_BYTES + size_of::<u32>() + size_of::<u8>() + PUBLIC_KEY_BYTES;
const PADDING_DELIMITER: u8 = 0x02;
const DELIMITER_BYTES: usize = 1;
/// The most plaintext one record of [`RECORD_SIZE`] carries beside its
/// header, delimiter, and tag, so a body never passes what every push
/// service accepts.
pub(crate) const MAX_PAYLOAD_BYTES: usize =
    RECORD_SIZE as usize - HEADER_BYTES - DELIMITER_BYTES - TAG_BYTES;
const KEY_INFO: &[u8] = b"WebPush: info\0";
const CEK_INFO: &[u8] = b"Content-Encoding: aes128gcm\0";
const NONCE_INFO: &[u8] = b"Content-Encoding: nonce\0";
const FIRST_BLOCK: &[u8] = &[0x01];

struct ContentKeys {
    cek: [u8; CEK_BYTES],
    nonce: [u8; NONCE_LEN],
}

/// Refuses `ua_public` unless it is a P-256 point a key agreement accepts.
pub(super) fn check_public_key(ua_public: &[u8; PUBLIC_KEY_BYTES]) -> Result<(), PushError> {
    let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())?;
    agree_ephemeral(
        private,
        &UnparsedPublicKey::new(&ECDH_P256, ua_public),
        |_| (),
    )
    .map_err(|_| PushError::SubscriptionKey)
}

/// The body that carries `payload` to the holder of `ua_public` and `auth`.
pub(super) fn encrypt(
    payload: &[u8],
    ua_public: &[u8; PUBLIC_KEY_BYTES],
    auth: &[u8; AUTH_BYTES],
) -> Result<Vec<u8>, PushError> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(PushError::PayloadTooLarge {
            bytes: payload.len(),
        });
    }
    let random = SystemRandom::new();
    let private = EphemeralPrivateKey::generate(&ECDH_P256, &random)?;
    let as_public = private.compute_public_key()?;
    let mut salt = [0; SALT_BYTES];
    random.fill(&mut salt)?;
    let keys = agree_ephemeral(
        private,
        &UnparsedPublicKey::new(&ECDH_P256, ua_public),
        |ecdh_secret| derive(ecdh_secret, ua_public, as_public.as_ref(), auth, &salt),
    )
    .map_err(|_| PushError::SubscriptionKey)?;
    seal(&keys, &salt, as_public.as_ref(), payload)
}

/// RFC 8291 §3.4: the secrets combined into the input keying material, and
/// from it the content encryption key and nonce of RFC 8188.
fn derive(
    ecdh_secret: &[u8],
    ua_public: &[u8],
    as_public: &[u8],
    auth: &[u8],
    salt: &[u8],
) -> ContentKeys {
    let ikm = expand(
        &extract(auth, ecdh_secret),
        &[KEY_INFO, ua_public, as_public],
    );
    let prk = extract(salt, ikm.as_ref());
    let mut keys = ContentKeys {
        cek: [0; CEK_BYTES],
        nonce: [0; NONCE_LEN],
    };
    keys.cek
        .copy_from_slice(&expand(&prk, &[CEK_INFO]).as_ref()[..CEK_BYTES]);
    keys.nonce
        .copy_from_slice(&expand(&prk, &[NONCE_INFO]).as_ref()[..NONCE_LEN]);
    keys
}

/// The header `salt || rs || idlen || as_public`, then `payload` and its
/// padding delimiter sealed as the only record.
fn seal(
    keys: &ContentKeys,
    salt: &[u8; SALT_BYTES],
    as_public: &[u8],
    payload: &[u8],
) -> Result<Vec<u8>, PushError> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &keys.cek)?);
    let mut record = Vec::with_capacity(payload.len() + DELIMITER_BYTES + TAG_BYTES);
    record.extend_from_slice(payload);
    record.push(PADDING_DELIMITER);
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(keys.nonce),
        Aad::empty(),
        &mut record,
    )?;
    let mut body = Vec::with_capacity(HEADER_BYTES + record.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(KEY_ID_BYTES);
    body.extend_from_slice(as_public);
    body.extend_from_slice(&record);
    Ok(body)
}

fn extract(salt: &[u8], ikm: &[u8]) -> Tag {
    hmac::sign(&hmac::Key::new(HMAC_SHA256, salt), ikm)
}

/// The first block of HKDF-Expand with SHA-256, which covers every length
/// this derivation asks for.
fn expand(prk: &Tag, info: &[&[u8]]) -> Tag {
    let mut context = Context::with_key(&hmac::Key::new(HMAC_SHA256, prk.as_ref()));
    for part in info {
        context.update(part);
    }
    context.update(FIRST_BLOCK);
    context.sign()
}

#[cfg(test)]
pub(super) mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
    use ring::rand::SystemRandom;
    use test_case::test_case;

    use super::{
        AUTH_BYTES, ContentKeys, HEADER_BYTES, KEY_INFO, MAX_PAYLOAD_BYTES, PADDING_DELIMITER,
        PUBLIC_KEY_BYTES, RECORD_SIZE, SALT_BYTES, derive, encrypt, expand, extract, seal,
    };
    use crate::push::PushError;

    pub(in crate::push) const UNCOMPRESSED_POINT: u8 = 0x04;
    const PLAINTEXT: &[u8] = b"When I grow up, I want to be a watermelon";
    const FILL: u8 = 0xa5;
    /// The user agent's public key of RFC 8291 Appendix A.
    pub(in crate::push) const UA_PUBLIC: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const AS_PUBLIC: &str =
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const ECDH_SECRET: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
    const PRK_KEY: &str = "Snr3JMxaHVDXHWJn5wdC52WjpCtd2EIEGBykDcZW32k";
    const IKM: &str = "S4lYMb_L0FxCeq0WhDx813KgSYqU26kOyzWUdsXYyrg";
    const PRK: &str = "09_eUZGrsvxChDCGRCdkLiDXrReGOEVeSCdCcPBSJSc";
    const CEK: &str = "oIhVW04MRdy2XN9CiKLxTg";
    const NONCE: &str = "4h_95klXJ5E_qnoN";
    const BODY: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";

    fn decoded(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    fn rfc_keys() -> ContentKeys {
        derive(
            &decoded(ECDH_SECRET),
            &decoded(UA_PUBLIC),
            &decoded(AS_PUBLIC),
            &decoded(AUTH),
            &decoded(SALT),
        )
    }

    /// What a user agent holding `private` reads from `body`.
    pub(in crate::push) fn open(
        body: &[u8],
        private: EphemeralPrivateKey,
        ua_public: &[u8],
        auth: &[u8],
    ) -> Vec<u8> {
        let (header, record) = body.split_at(HEADER_BYTES);
        let (salt, rest) = header.split_at(SALT_BYTES);
        let (record_size, rest) = rest.split_at(size_of::<u32>());
        assert_eq!(record_size, RECORD_SIZE.to_be_bytes());
        assert_eq!(usize::from(rest[0]), PUBLIC_KEY_BYTES);
        let as_public = &rest[1..];
        let keys = agree_ephemeral(
            private,
            &UnparsedPublicKey::new(&ECDH_P256, as_public),
            |secret| derive(secret, ua_public, as_public, auth, salt),
        )
        .unwrap();
        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &keys.cek).unwrap());
        let mut record = record.to_vec();
        let opened = key
            .open_in_place(
                Nonce::assume_unique_for_key(keys.nonce),
                Aad::empty(),
                &mut record,
            )
            .unwrap();
        let (delimiter, plaintext) = opened.split_last().unwrap();
        assert_eq!(*delimiter, PADDING_DELIMITER);
        plaintext.to_vec()
    }

    #[test]
    fn push_derivation_matches_rfc_8291_intermediate_values() {
        let prk_key = extract(&decoded(AUTH), &decoded(ECDH_SECRET));
        let ikm = expand(
            &prk_key,
            &[KEY_INFO, &decoded(UA_PUBLIC), &decoded(AS_PUBLIC)],
        );
        let prk = extract(&decoded(SALT), ikm.as_ref());
        let keys = rfc_keys();

        assert_eq!(prk_key.as_ref(), decoded(PRK_KEY));
        assert_eq!(ikm.as_ref(), decoded(IKM));
        assert_eq!(prk.as_ref(), decoded(PRK));
        assert_eq!(keys.cek.to_vec(), decoded(CEK));
        assert_eq!(keys.nonce.to_vec(), decoded(NONCE));
    }

    #[test]
    fn push_seal_produces_the_rfc_8291_body() {
        let salt: [u8; SALT_BYTES] = decoded(SALT).try_into().unwrap();

        let body = seal(&rfc_keys(), &salt, &decoded(AS_PUBLIC), PLAINTEXT).unwrap();

        assert_eq!(body, decoded(BODY));
    }

    #[test_case(b"" ; "empty")]
    #[test_case(PLAINTEXT ; "short")]
    #[test_case(&[FILL; MAX_PAYLOAD_BYTES] ; "largest")]
    fn push_round_trip_decrypts_at_the_user_agent(payload: &[u8]) {
        let random = SystemRandom::new();
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &random).unwrap();
        let ua_public: [u8; PUBLIC_KEY_BYTES] = private
            .compute_public_key()
            .unwrap()
            .as_ref()
            .try_into()
            .unwrap();
        let auth = [FILL; AUTH_BYTES];

        let body = encrypt(payload, &ua_public, &auth).unwrap();

        assert!(body.len() <= RECORD_SIZE as usize);
        assert_eq!(open(&body, private, &ua_public, &auth), payload);
    }

    #[test]
    fn push_oversize_payload_is_refused() {
        let payload = [0; MAX_PAYLOAD_BYTES + 1];

        let refused = encrypt(&payload, &[0; PUBLIC_KEY_BYTES], &[0; AUTH_BYTES]);

        assert!(matches!(
            refused,
            Err(PushError::PayloadTooLarge { bytes }) if bytes == payload.len()
        ));
    }

    #[test]
    fn push_key_off_the_curve_is_refused() {
        let mut ua_public = [0; PUBLIC_KEY_BYTES];
        ua_public[0] = UNCOMPRESSED_POINT;

        let refused = encrypt(PLAINTEXT, &ua_public, &[0; AUTH_BYTES]);

        assert!(matches!(refused, Err(PushError::SubscriptionKey)));
    }
}
