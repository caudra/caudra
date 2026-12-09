//! The self-signed identities the relay and its remote issuer prove to each other over mutual
//! TLS, each pinned by the SHA-256 of its certificate's DER.

use std::{
    fmt::{self, Write as _},
    fs::File,
    io::{self, Read, Write as _},
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};
#[cfg(unix)]
use std::{fs::Permissions, os::unix::fs::PermissionsExt};

use rcgen::{CertificateParams, KeyPair};
use ring::digest::{SHA256, SHA256_OUTPUT_LEN, digest};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig,
    SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use tempfile::Builder;
use thiserror::Error;
use tracing::info;

use crate::tls::{ALPN_HTTP1, crypto_provider};

const HEX_DIGITS: usize = 2 * SHA256_OUTPUT_LEN;
const HEX_RADIX: u32 = 16;
#[cfg(unix)]
const IDENTITY_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const PERMISSION_BITS: u32 = 0o777;
/// The group and other permission bits, none of which an identity file may set.
#[cfg(unix)]
const SHARED_MODE_BITS: u32 = 0o077;
const CURRENT_DIRECTORY: &str = ".";

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("identity file failed: {0}")]
    Io(#[from] io::Error),
    #[error("identity file holds no PEM certificate and key")]
    Pem,
    #[error("identity could not be made: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("identity does not load into TLS: {0}")]
    Tls(#[from] rustls::Error),
    #[error(
        "identity file {path} is open to other users (mode {mode:o}), so its key may have leaked. Make it owner-only with chmod 600, or replace it and update the peer's pin"
    )]
    Exposed { path: PathBuf, mode: u32 },
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "a certificate pin is {HEX_DIGITS} hexadecimal characters, the SHA-256 of the certificate's DER"
)]
pub struct PinError;

/// The SHA-256 of a certificate's DER. The all-zero pin is valid and matches nothing, so a
/// host can start, create its identity and log its pin before it knows its peer's.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CertPin([u8; SHA256_OUTPUT_LEN]);

impl CertPin {
    pub fn of(der: &[u8]) -> Self {
        let mut pin = [0; SHA256_OUTPUT_LEN];
        pin.copy_from_slice(digest(&SHA256, der).as_ref());
        Self(pin)
    }

    pub fn is_unset(&self) -> bool {
        self.0.iter().all(|&byte| byte == 0)
    }

    fn matches(&self, der: &[u8]) -> bool {
        !self.is_unset() && Self::of(der) == *self
    }
}

impl FromStr for CertPin {
    type Err = PinError;

    fn from_str(text: &str) -> Result<Self, PinError> {
        if text.len() != HEX_DIGITS {
            return Err(PinError);
        }
        let digit = |byte: u8| char::from(byte).to_digit(HEX_RADIX).ok_or(PinError);
        let mut pin = [0; SHA256_OUTPUT_LEN];
        let (pairs, _) = text.as_bytes().as_chunks::<2>();
        for (byte, &[high, low]) in pin.iter_mut().zip(pairs) {
            let value = digit(high)? * HEX_RADIX + digit(low)?;
            *byte = u8::try_from(value).map_err(|_| PinError)?;
        }
        Ok(Self(pin))
    }
}

impl fmt::Display for CertPin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

impl fmt::Debug for CertPin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut hex = String::with_capacity(HEX_DIGITS);
        let _ = write!(hex, "{self}");
        formatter.debug_tuple("CertPin").field(&hex).finish()
    }
}

/// A self-signed certificate and its key, kept together in one PEM file.
pub struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Identity {
    /// Loads the identity in `path`, refusing a file other users may read, or makes one for
    /// `name` and saves it owner-only when the file is missing. Logs its pin either way.
    pub fn load_or_create(path: &Path, name: &str) -> Result<Self, IdentityError> {
        let (identity, created) = match File::open(path) {
            Ok(file) => (Self::load(path, file)?, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (identity, pem) = Self::generate(name)?;
                save_new(path, &pem)?;
                (identity, true)
            }
            Err(error) => return Err(error.into()),
        };
        info!(path = %path.display(), pin = %identity.pin(), created, "identity ready");
        Ok(identity)
    }

    fn load(path: &Path, mut file: File) -> Result<Self, IdentityError> {
        check_owner_only(path, &file)?;
        let mut pem = Vec::new();
        file.read_to_end(&mut pem)?;
        Self::from_pem(&pem)
    }

    /// A fresh identity for `name` and the PEM that keeps it.
    pub fn generate(name: &str) -> Result<(Self, String), IdentityError> {
        let key = KeyPair::generate()?;
        let certificate = CertificateParams::new(vec![name.to_owned()])?.self_signed(&key)?;
        let pem = format!("{}{}", certificate.pem(), key.serialize_pem());
        Ok((Self::from_pem(pem.as_bytes())?, pem))
    }

    fn from_pem(pem: &[u8]) -> Result<Self, IdentityError> {
        Ok(Self {
            cert: CertificateDer::from_pem_slice(pem).map_err(|_| IdentityError::Pem)?,
            key: PrivateKeyDer::from_pem_slice(pem).map_err(|_| IdentityError::Pem)?,
        })
    }

    pub fn pin(&self) -> CertPin {
        CertPin::of(&self.cert)
    }

    /// The issuer's side: presents this identity and admits only the clients `peers` pin.
    pub fn server_config(&self, peers: &[CertPin]) -> Result<ServerConfig, IdentityError> {
        let mut config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(Arc::new(PinnedPeer::new(peers.to_vec())))
            .with_single_cert(vec![self.cert.clone()], self.key.clone_key())?;
        config.alpn_protocols = vec![ALPN_HTTP1.to_vec()];
        Ok(config)
    }

    /// The relay's side: presents this identity and trusts only the server `peer` pins,
    /// whatever name it dials.
    pub fn client_config(&self, peer: CertPin) -> Result<ClientConfig, IdentityError> {
        let mut config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedPeer::new(vec![peer])))
            .with_client_auth_cert(vec![self.cert.clone()], self.key.clone_key())?;
        config.alpn_protocols = vec![ALPN_HTTP1.to_vec()];
        Ok(config)
    }
}

#[cfg(unix)]
pub(crate) fn check_owner_only(path: &Path, file: &File) -> Result<(), IdentityError> {
    let mode = file.metadata()?.permissions().mode() & PERMISSION_BITS;
    match mode & SHARED_MODE_BITS {
        0 => Ok(()),
        _ => Err(IdentityError::Exposed {
            path: path.to_owned(),
            mode,
        }),
    }
}

#[cfg(not(unix))]
pub(crate) fn check_owner_only(_path: &Path, _file: &File) -> Result<(), IdentityError> {
    Ok(())
}

/// Writes `pem` to a temporary file beside `path`, owner-only, and moves it into place unless
/// `path` exists by then, so a crash never leaves a partial identity behind.
pub(crate) fn save_new(path: &Path, pem: &str) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new(CURRENT_DIRECTORY));
    let builder = &mut Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(IDENTITY_FILE_MODE));
    let mut file = builder.tempfile_in(directory)?;
    file.write_all(pem.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}

/// Accepts exactly the certificates its pins name, on either end of a connection.
#[derive(Debug)]
struct PinnedPeer {
    pins: Vec<CertPin>,
    provider: Arc<CryptoProvider>,
}

impl PinnedPeer {
    fn new(pins: Vec<CertPin>) -> Self {
        Self {
            pins,
            provider: crypto_provider(),
        }
    }

    fn check(&self, end_entity: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        match self.pins.iter().any(|pin| pin.matches(end_entity)) {
            true => Ok(()),
            false => Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
        }
    }

    fn tls12(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn tls13(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ServerCertVerifier for PinnedPeer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls12(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for PinnedPeer {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.check(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls12(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::{
        fs::{self, Permissions},
        os::unix::fs::PermissionsExt,
    };

    use std::sync::Arc;

    use rustls::{NamedGroup, pki_types::ServerName};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::duplex;
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::{CertPin, Identity, PinError};
    #[cfg(unix)]
    use super::{IDENTITY_FILE_MODE, IdentityError, PERMISSION_BITS};

    const NAME: &str = "caudra-relay";
    const FILE: &str = "identity.pem";
    const ZERO: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const PLACEHOLDER: &str = "REPLACE_WITH_ISSUER_CERT_SHA256";
    const SHORT: &str = "00ff";
    const NOT_HEX: &str = "zz00000000000000000000000000000000000000000000000000000000000000";
    const SIGNED: &str = "+f00000000000000000000000000000000000000000000000000000000000000";
    const NON_ASCII: &str = "é00000000000000000000000000000000000000000000000000000000000000";
    #[cfg(unix)]
    const GROUP_READABLE: u32 = 0o640;
    const PIPE: usize = 64 * 1024;

    #[test]
    fn an_identity_is_created_once_owner_only_and_reloaded() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        let created = Identity::load_or_create(&path, NAME).unwrap();
        let reloaded = Identity::load_or_create(&path, NAME).unwrap();
        assert_eq!(reloaded.pin(), created.pin());
        assert_eq!(CertPin::of(&created.cert), created.pin());
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & PERMISSION_BITS,
            IDENTITY_FILE_MODE
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_identity_other_users_may_read_is_refused() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        Identity::load_or_create(&path, NAME).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(GROUP_READABLE)).unwrap();
        assert!(matches!(
            Identity::load_or_create(&path, NAME),
            Err(IdentityError::Exposed {
                mode: GROUP_READABLE,
                ..
            })
        ));
    }

    #[test]
    fn a_pin_prints_as_the_lower_case_hex_it_parses_from() {
        let (identity, _) = Identity::generate(NAME).unwrap();
        let printed = identity.pin().to_string();
        assert_eq!(printed, printed.to_lowercase());
        assert_eq!(printed.parse(), Ok(identity.pin()));
        assert_eq!(printed.to_uppercase().parse(), Ok(identity.pin()));
    }

    #[test]
    fn the_all_zero_pin_parses_and_matches_nothing() {
        let pin: CertPin = ZERO.parse().unwrap();
        let (identity, _) = Identity::generate(NAME).unwrap();
        assert!(pin.is_unset());
        assert!(!pin.matches(&identity.cert));
        assert!(identity.pin().matches(&identity.cert));
    }

    #[test_case(PLACEHOLDER ; "placeholder")]
    #[test_case(SHORT ; "short")]
    #[test_case(NOT_HEX ; "not_hex")]
    #[test_case(SIGNED ; "leading_sign")]
    #[test_case(NON_ASCII ; "non_ascii")]
    #[test_case("" ; "empty")]
    fn a_malformed_pin_is_refused(text: &str) {
        assert_eq!(text.parse::<CertPin>(), Err(PinError));
    }

    #[tokio::test]
    async fn relay_and_issuer_agree_on_the_post_quantum_key_exchange() {
        let (issuer, _) = Identity::generate(NAME).unwrap();
        let (relay, _) = Identity::generate(NAME).unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(issuer.server_config(&[relay.pin()]).unwrap()));
        let connector = TlsConnector::from(Arc::new(relay.client_config(issuer.pin()).unwrap()));
        let (client_io, server_io) = duplex(PIPE);

        let (accepted, connected) = tokio::join!(
            acceptor.accept(server_io),
            connector.connect(ServerName::try_from(NAME).unwrap(), client_io)
        );

        let (accepted, connected) = (accepted.unwrap(), connected.unwrap());
        let groups = [
            accepted.get_ref().1.negotiated_key_exchange_group(),
            connected.get_ref().1.negotiated_key_exchange_group(),
        ]
        .map(|group| group.map(|group| group.name()));
        assert_eq!(groups, [Some(NamedGroup::X25519MLKEM768); 2]);
    }
}
