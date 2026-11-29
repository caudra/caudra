//! The relay host's own TLS: a certificate slot that renewal swaps without a restart, and the
//! TLS-ALPN-01 challenge certificates a CA validates the relay host with.

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
};

use caudra_connect::{
    quic_tunnel::{TunnelSide, transport_config},
    wire::QUIC_ALPN,
};
use quinn::{ServerConfig as QuinnServerConfig, crypto::rustls::QuicServerConfig};
use rcgen::{CertificateParams, CustomExtension, DistinguishedName, KeyPair};
use ring::digest::SHA256_OUTPUT_LEN;
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
    version::TLS13,
};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

use crate::issuer::IssueError;

pub use caudra_proxy::tls::crypto_provider;

pub(crate) const ALPN_HTTP1: &[u8] = b"http/1.1";
/// The protocol a CA validating TLS-ALPN-01 offers, and nothing else (RFC 8737).
pub(crate) const ALPN_ACME_TLS: &[u8] = b"acme-tls/1";

pub fn certified_key(chain_pem: &str, key_pkcs8: &[u8]) -> Result<CertifiedKey, rustls::Error> {
    let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| rustls::Error::General("relay certificate chain is not PEM".into()))?;
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pkcs8.to_vec()));
    let signing_key = crypto_provider().key_provider.load_private_key(key)?;
    Ok(CertifiedKey::new(chain, signing_key))
}

pub(crate) fn key_and_csr(names: Vec<String>) -> Result<(Vec<u8>, Vec<u8>), rcgen::Error> {
    let key = KeyPair::generate()?;
    let mut params = CertificateParams::new(names)?;
    params.distinguished_name = DistinguishedName::new();
    let csr = params.serialize_request(&key)?;
    Ok((key.serialize_der(), csr.der().to_vec()))
}

pub(crate) fn certificate_names_match(chain_pem: &str, names: &[String]) -> bool {
    let Ok(der) = CertificateDer::from_pem_slice(chain_pem.as_bytes()) else {
        return false;
    };
    let Ok((_, certificate)) = parse_x509_certificate(&der) else {
        return false;
    };
    let Ok(Some(san)) = certificate.subject_alternative_name() else {
        return false;
    };
    let actual = &san.value.general_names;
    actual.len() == names.len()
        && names.iter().all(|name| {
            actual
                .iter()
                .any(|actual| matches!(actual, GeneralName::DNSName(actual) if *actual == name))
        })
}

/// The TLS-ALPN-01 challenge certificates the relay presents while a CA validates them, by host.
#[derive(Debug, Default)]
pub struct AlpnChallenges(RwLock<HashMap<String, Arc<CertifiedKey>>>);

impl AlpnChallenges {
    /// Presents a self-signed certificate for `host` that carries the key authorization's
    /// SHA-256 in its critical acmeIdentifier extension, to `acme-tls/1` handshakes only.
    pub fn insert(&self, host: &str, digest: &[u8; SHA256_OUTPUT_LEN]) -> Result<(), IssueError> {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::new(vec![host.to_owned()])?;
        params.custom_extensions = vec![CustomExtension::new_acme_identifier(digest)];
        let certificate = params.self_signed(&key)?;
        let signing_key = crypto_provider()
            .key_provider
            .load_private_key(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                key.serialize_der(),
            )))?;
        let challenge = CertifiedKey::new(vec![certificate.der().clone()], signing_key);
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_owned(), Arc::new(challenge));
        Ok(())
    }

    pub fn remove(&self, host: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(host);
    }

    fn get(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(host)
            .cloned()
    }
}

/// The certificate of each host the relay terminates, by SNI, which renewal swaps without a
/// restart. A handshake for a host without one fails, except a CA's `acme-tls/1` handshake
/// for a host with a challenge pending.
#[derive(Debug, Default)]
pub struct CertificateSlot {
    current: RwLock<HashMap<String, Arc<CertifiedKey>>>,
    challenges: Arc<AlpnChallenges>,
}

impl CertificateSlot {
    pub fn new(challenges: Arc<AlpnChallenges>) -> Self {
        Self {
            current: RwLock::default(),
            challenges,
        }
    }

    pub fn replace(&self, host: &str, key: CertifiedKey) {
        self.current
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_ascii_lowercase(), Arc::new(key));
    }
}

impl ResolvesServerCert for CertificateSlot {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name()?.to_ascii_lowercase();
        let validating = hello
            .alpn()
            .is_some_and(|mut protocols| protocols.any(|protocol| protocol == ALPN_ACME_TLS));
        if validating {
            return self.challenges.get(&host);
        }
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&host)
            .cloned()
    }
}

/// `acme-tls/1` comes first, so a validating CA gets it whatever else it offers.
pub fn server_config(slot: Arc<CertificateSlot>) -> Result<ServerConfig, rustls::Error> {
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(slot);
    config.alpn_protocols = vec![ALPN_ACME_TLS.to_vec(), ALPN_HTTP1.to_vec()];
    Ok(config)
}

/// The relay endpoint's QUIC: TLS 1.3 with the relay's certificates, for device tunnels only.
pub fn quic_server_config(slot: Arc<CertificateSlot>) -> Result<QuinnServerConfig, rustls::Error> {
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_cert_resolver(slot);
    config.alpn_protocols = vec![QUIC_ALPN.to_vec()];
    let crypto = QuicServerConfig::try_from(config)
        .map_err(|_| rustls::Error::General("no QUIC initial cipher suite".into()))?;
    let mut config = QuinnServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(Arc::new(transport_config(TunnelSide::Relay)));
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::Arc,
    };

    use caudra_connect::wire::QUIC_ALPN;
    use caudra_proxy::tls::testing::{classical, post_quantum_only};
    use quinn::{ClientConfig as QuinnClientConfig, Endpoint, crypto::rustls::QuicClientConfig};
    use rcgen::{CertificateParams, KeyPair};
    use rustls::{
        ClientConfig, DigitallySignedStruct, NamedGroup, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::CryptoProvider,
        pki_types::{CertificateDer, ServerName, UnixTime},
        version::TLS13,
    };
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::{
        io::duplex,
        net::{TcpListener, TcpStream},
    };
    use tokio_rustls::{TlsAcceptor, TlsConnector};
    use tokio_util::sync::CancellationToken;
    use x509_parser::{
        extensions::{GeneralName, ParsedExtension},
        oid_registry::Oid,
        parse_x509_certificate,
    };

    use super::{
        ALPN_ACME_TLS, ALPN_HTTP1, AlpnChallenges, CertificateSlot, certified_key, crypto_provider,
        quic_server_config, server_config,
    };
    use crate::{
        Authority, AuthorityConfig, DeferredIssuer, DeviceAuthority, OwnCertificate, Registry,
        Relay, RelayConfig,
    };

    const HOST: &str = "relay.test";
    const OTHER_HOST: &str = "other.test";
    const APEX_HOST: &str = "caudra.test";
    const APEX_REDIRECT: &str = "https://caudra.ai/";
    const DEVICE_ZONE: &str = "d.caudra.test";
    const DB_FILE: &str = "relay.db";
    const DIGEST: [u8; 32] = [7; 32];
    /// id-pe-acmeIdentifier, RFC 8737.
    const ACME_IDENTIFIER: &[u64] = &[1, 3, 6, 1, 5, 5, 7, 1, 31];
    const PIPE: usize = 64 * 1024;
    /// DER OCTET STRING of 32 bytes, which wraps the digest in the extension.
    const OCTET_STRING_HEADER: [u8; 2] = [0x04, 0x20];

    /// A CA's validator, which reads the challenge certificate rather than trusting it. Its
    /// critical acmeIdentifier extension fails path validation by design.
    #[derive(Debug)]
    struct Validator;

    impl ServerCertVerifier for Validator {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            crypto_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    /// Handshakes with `slot` as `host` offering `alpn`, on `client`. Returns the certificate
    /// presented, the protocol agreed, and the key exchange.
    async fn handshake(
        client: Arc<CryptoProvider>,
        slot: Arc<CertificateSlot>,
        host: &str,
        alpn: &[u8],
    ) -> Option<(Vec<u8>, Vec<u8>, NamedGroup)> {
        let mut client = ClientConfig::builder_with_provider(client)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Validator))
            .with_no_client_auth();
        client.alpn_protocols = vec![alpn.to_vec()];
        let (client_io, server_io) = duplex(PIPE);
        let server = TlsAcceptor::from(Arc::new(server_config(slot).unwrap())).accept(server_io);
        let name = ServerName::try_from(host.to_owned()).unwrap();
        let client = TlsConnector::from(Arc::new(client)).connect(name, client_io);
        let (_, client) = tokio::join!(server, client);
        let client = client.ok()?;
        let connection = client.get_ref().1;
        Some((
            connection.peer_certificates()?[0].to_vec(),
            connection.alpn_protocol()?.to_vec(),
            connection.negotiated_key_exchange_group()?.name(),
        ))
    }

    /// A slot holding a self-signed certificate for [`HOST`].
    fn own_certificate() -> Arc<CertificateSlot> {
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(vec![HOST.to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let slot = Arc::new(CertificateSlot::default());
        slot.replace(
            HOST,
            certified_key(&certificate.pem(), &key.serialize_der()).unwrap(),
        );
        slot
    }

    #[test_case(crypto_provider(), NamedGroup::X25519MLKEM768 ; "upgraded_client")]
    #[test_case(classical(), NamedGroup::X25519 ; "classical_client")]
    #[tokio::test]
    async fn relay_tls_agrees_on(client: Arc<CryptoProvider>, group: NamedGroup) {
        let (_, _, agreed) = handshake(client, own_certificate(), HOST, ALPN_HTTP1)
            .await
            .unwrap();
        assert_eq!(agreed, group);
    }

    /// quinn does not say which group a handshake agreed on, so the post-quantum client offers
    /// nothing else.
    #[test_case(post_quantum_only() ; "post_quantum_only_client")]
    #[test_case(classical() ; "classical_client")]
    #[tokio::test]
    async fn relay_quic_accepts(client: Arc<CryptoProvider>) {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let server =
            Endpoint::server(quic_server_config(own_certificate()).unwrap(), loopback).unwrap();
        let mut tls = ClientConfig::builder_with_provider(client)
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Validator))
            .with_no_client_auth();
        tls.alpn_protocols = vec![QUIC_ALPN.to_vec()];
        let config = QuinnClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
        let client = Endpoint::client(loopback).unwrap();
        let connecting = client
            .connect_with(config, server.local_addr().unwrap(), HOST)
            .unwrap();

        let (connected, accepted) =
            tokio::join!(connecting, async { server.accept().await.unwrap().await });

        connected.unwrap();
        accepted.unwrap();
    }

    #[test_case(HOST, ALPN_ACME_TLS, true ; "validation")]
    #[test_case(HOST, ALPN_HTTP1, false ; "browser_before_the_certificate")]
    #[test_case(OTHER_HOST, ALPN_ACME_TLS, false ; "other_host")]
    #[tokio::test]
    async fn a_pending_challenge_answers_only_its_validation(
        host: &str,
        alpn: &[u8],
        answered: bool,
    ) {
        let challenges = Arc::new(AlpnChallenges::default());
        challenges.insert(HOST, &DIGEST).unwrap();
        let slot = Arc::new(CertificateSlot::new(challenges));

        let presented = handshake(crypto_provider(), slot, host, alpn).await;

        assert_eq!(presented.is_some(), answered);
        let Some((der, protocol, _)) = presented else {
            return;
        };
        assert_eq!(protocol, ALPN_ACME_TLS);
        let (_, certificate) = parse_x509_certificate(&der).unwrap();
        let acme_identifier = certificate
            .get_extension_unique(&Oid::from(ACME_IDENTIFIER).unwrap())
            .unwrap()
            .unwrap();
        assert!(acme_identifier.critical);
        assert_eq!(
            acme_identifier.value,
            [OCTET_STRING_HEADER.as_slice(), &DIGEST].concat()
        );
        let names = certificate
            .extensions()
            .iter()
            .find_map(|extension| match extension.parsed_extension() {
                ParsedExtension::SubjectAlternativeName(names) => Some(&names.general_names),
                _ => None,
            })
            .unwrap();
        assert!(matches!(names.as_slice(), [GeneralName::DNSName(name)] if *name == HOST));
    }

    #[test_case(HOST ; "relay")]
    #[test_case(APEX_HOST ; "apex")]
    #[tokio::test]
    async fn router_answers_tls_alpn_before_it_has_a_certificate(host: &str) {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let mut config = RelayConfig::new(HOST, DEVICE_ZONE);
        config
            .set_apex(Some(APEX_HOST), Some(APEX_REDIRECT))
            .unwrap();
        let issuer = Arc::new(DeferredIssuer::default());
        let authority = Authority::start(
            AuthorityConfig::from(&config),
            registry.clone(),
            issuer.clone(),
        )
        .await
        .unwrap();
        let challenges = Arc::new(AlpnChallenges::default());
        challenges.insert(HOST, &DIGEST).unwrap();
        challenges.insert(APEX_HOST, &DIGEST).unwrap();
        let own = OwnCertificate { issuer, challenges };
        let relay = Relay::start(config, registry, DeviceAuthority::Local(authority), own)
            .await
            .unwrap();
        assert!(!*relay.shared().ready.borrow());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut listening = relay.listening();
        let stop = CancellationToken::new();
        let serving =
            tokio::spawn(relay.serve(vec![listener], Vec::new(), stop.clone().cancelled_owned()));
        listening.wait_for(|listening| *listening).await.unwrap();
        let mut client = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Validator))
            .with_no_client_auth();
        client.alpn_protocols = vec![ALPN_ACME_TLS.to_vec()];
        let connector = TlsConnector::from(Arc::new(client));
        let stream = connector
            .connect(
                ServerName::try_from(host.to_owned()).unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stream.get_ref().1.alpn_protocol(), Some(ALPN_ACME_TLS));
        let der = &stream.get_ref().1.peer_certificates().unwrap()[0];
        let (_, certificate) = parse_x509_certificate(der).unwrap();
        let names = certificate.subject_alternative_name().unwrap().unwrap();
        assert!(
            matches!(names.value.general_names.as_slice(), [GeneralName::DNSName(name)] if *name == host)
        );
        stop.cancel();
        serving.await.unwrap();
    }

    #[tokio::test]
    async fn a_removed_challenge_is_no_longer_answered() {
        let challenges = Arc::new(AlpnChallenges::default());
        challenges.insert(HOST, &DIGEST).unwrap();
        challenges.remove(HOST);
        let slot = Arc::new(CertificateSlot::new(challenges));

        assert!(
            handshake(crypto_provider(), slot, HOST, ALPN_ACME_TLS)
                .await
                .is_none()
        );
    }
}
