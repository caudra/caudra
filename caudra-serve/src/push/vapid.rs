//! RFC 8292 VAPID: the server's one signing key, kept owner-only in the
//! state directory, and the `Authorization` header it signs for a push
//! service.

use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use jiff::Timestamp;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde::Serialize;
use url::Url;

use super::PushError;

pub(super) const KEY_DIRECTORY: &str = "push";
const KEY_FILE: &str = "vapid.pk8";
/// A PKCS#8 P-256 key takes 138 bytes.
const KEY_FILE_LIMIT: usize = 1024;
const SUBJECT: &str = "https://caudra.ai";
const TOKEN_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// RFC 8292 §2: push services refuse a token that expires later than this.
const MAX_TOKEN_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const _: () = assert!(TOKEN_LIFETIME.as_secs() <= MAX_TOKEN_LIFETIME.as_secs());
const JWT_TYPE: &str = "JWT";
/// ECDSA on P-256 with SHA-256, the only algorithm RFC 8292 allows.
const JWT_ALGORITHM: &str = "ES256";
const JWT_SEPARATOR: char = '.';
const SCHEME_PREFIX: &str = "vapid t=";
const KEY_PREFIX: &str = ", k=";
const JWT_HEADER: Header = Header {
    typ: JWT_TYPE,
    alg: JWT_ALGORITHM,
};

#[derive(Serialize)]
struct Header {
    typ: &'static str,
    alg: &'static str,
}

#[derive(Serialize)]
struct Claims<'a> {
    aud: &'a str,
    exp: i64,
    sub: &'static str,
}

pub(crate) struct Vapid {
    key: EcdsaKeyPair,
    random: SystemRandom,
}

impl Vapid {
    /// The key in `state_dir`, made there on first use. Reads and may write
    /// a file, so call it off the async runtime.
    pub(crate) fn open(state_dir: &Path) -> Result<Self, PushError> {
        let random = SystemRandom::new();
        let file = PrivateFile::new(state_dir.join(KEY_DIRECTORY).join(KEY_FILE), KEY_FILE_LIMIT)?;
        let pkcs8 = loop {
            let snapshot = file.load()?;
            if let Some(pkcs8) = snapshot.data {
                break pkcs8;
            }
            let made = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random)?;
            match file.compare_exchange(&snapshot.revision, Some(made.as_ref())) {
                Ok(_) => {
                    tracing::info!(path = %file.path().display(), "made the web push signing key");
                    break made.as_ref().to_vec();
                }
                Err(PrivateFileError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        };
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &random)
            .map_err(|source| PushError::StoredKey {
                path: file.path().to_owned(),
                source,
            })?;
        Ok(Self { key, random })
    }

    /// The uncompressed public key, base64url, as a subscriber passes it
    /// as `applicationServerKey`.
    pub(crate) fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.key.public_key())
    }

    /// `vapid t=<jwt>, k=<public key>` for a push to `endpoint`, valid for
    /// [`TOKEN_LIFETIME`] from `now`. RFC 8292 §2 names the Unicode
    /// serialization of the endpoint's origin as the audience.
    pub(crate) fn authorization(
        &self,
        endpoint: &Url,
        now: Timestamp,
    ) -> Result<String, PushError> {
        let audience = endpoint.origin().unicode_serialization();
        let claims = Claims {
            aud: &audience,
            exp: now.as_second() + TOKEN_LIFETIME.as_secs().cast_signed(),
            sub: SUBJECT,
        };
        let mut token = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&JWT_HEADER)?);
        token.push(JWT_SEPARATOR);
        token.push_str(&URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?));
        let signature = self.key.sign(&self.random, token.as_bytes())?;
        token.push(JWT_SEPARATOR);
        token.push_str(&URL_SAFE_NO_PAD.encode(signature));
        Ok(format!(
            "{SCHEME_PREFIX}{token}{KEY_PREFIX}{}",
            self.public_key()
        ))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use jiff::Timestamp;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
    use serde_json::Value;
    use test_case::test_case;
    use url::Url;

    use super::{
        JWT_ALGORITHM, JWT_SEPARATOR, KEY_DIRECTORY, KEY_FILE, KEY_PREFIX, SCHEME_PREFIX, SUBJECT,
        TOKEN_LIFETIME, Vapid,
    };
    use crate::connect::private_state;

    const ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/abc:def?x=1";
    const AUDIENCE: &str = "https://fcm.googleapis.com";
    const IDN_ENDPOINT: &str = "https://xn--bcher-kva.example:8443/push/abc";
    const IDN_AUDIENCE: &str = "https://bücher.example:8443";
    const NOW: i64 = 1_700_000_000;
    #[cfg(unix)]
    const OWNER_READ_WRITE: u32 = 0o600;
    #[cfg(unix)]
    const OWNER_ONLY: u32 = 0o700;
    #[cfg(unix)]
    const MODE_BITS: u32 = 0o777;

    #[test_case(ENDPOINT, AUDIENCE ; "ascii")]
    #[test_case(IDN_ENDPOINT, IDN_AUDIENCE ; "internationalized")]
    fn push_vapid_header_carries_a_token_its_key_verifies(endpoint: &str, audience: &str) {
        let state = private_state();
        let vapid = Vapid::open(state.path()).unwrap();
        let now = Timestamp::from_second(NOW).unwrap();

        let header = vapid
            .authorization(&Url::parse(endpoint).unwrap(), now)
            .unwrap();

        let (token, key) = header
            .strip_prefix(SCHEME_PREFIX)
            .unwrap()
            .split_once(KEY_PREFIX)
            .unwrap();
        assert_eq!(key, vapid.public_key());
        let (signed, signature) = token.rsplit_once(JWT_SEPARATOR).unwrap();
        UnparsedPublicKey::new(
            &ECDSA_P256_SHA256_FIXED,
            URL_SAFE_NO_PAD.decode(key).unwrap(),
        )
        .verify(
            signed.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature).unwrap(),
        )
        .unwrap();
        let (header, claims) = signed.split_once(JWT_SEPARATOR).unwrap();
        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
        assert_eq!(header["alg"], JWT_ALGORITHM);
        assert_eq!(claims["aud"], audience);
        assert_eq!(claims["sub"], SUBJECT);
        assert_eq!(
            claims["exp"].as_i64().unwrap() - NOW,
            TOKEN_LIFETIME.as_secs().cast_signed()
        );
    }

    #[test]
    fn push_vapid_key_is_made_once_and_kept() {
        let state = private_state();

        let made = Vapid::open(state.path()).unwrap().public_key();
        let reopened = Vapid::open(state.path()).unwrap().public_key();

        let directory = state.path().join(KEY_DIRECTORY);
        assert_eq!(made, reopened);
        assert!(directory.join(KEY_FILE).is_file());
        #[cfg(unix)]
        {
            let directory_mode = fs::metadata(&directory).unwrap().permissions().mode();
            let file_mode = fs::metadata(directory.join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(directory_mode & MODE_BITS, OWNER_ONLY);
            assert_eq!(file_mode & MODE_BITS, OWNER_READ_WRITE);
        }
    }
}
