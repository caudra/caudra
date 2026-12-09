//! The one rustls provider every TLS handshake between Caudra endpoints names: AWS-LC with the
//! hybrid X25519MLKEM768 key exchange listed first. A peer that offers only X25519 still
//! connects, since the hybrid hello carries an X25519 share as well.

use std::sync::{Arc, LazyLock};

use rustls::crypto::{CryptoProvider, aws_lc_rs};

static PROVIDER: LazyLock<Arc<CryptoProvider>> =
    LazyLock::new(|| Arc::new(aws_lc_rs::default_provider()));

/// Never installed as the process default: the workspace builds rustls with ring as well, so
/// every config names its provider.
pub fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::clone(&PROVIDER)
}

/// Peers of other builds, and which key exchange a server agreed on where the connection does
/// not say, as quinn's does not.
#[cfg(debug_assertions)]
pub mod testing {
    use std::sync::{Arc, Mutex, PoisonError};

    use rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768;
    use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
    use rustls::crypto::{
        ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SupportedKxGroup, ring,
    };
    use rustls::{Error, NamedGroup, ProtocolVersion};

    use super::crypto_provider;

    /// The provider earlier builds named: ring, which has no post-quantum key exchange, with
    /// the key exchange order rustls gave it then.
    #[expect(deprecated, reason = "earlier builds named ring")]
    pub fn classical() -> Arc<CryptoProvider> {
        Arc::new(CryptoProvider {
            kx_groups: vec![X25519, SECP256R1, SECP384R1],
            ..ring::default_provider()
        })
    }

    /// A peer that offers or accepts X25519MLKEM768 and nothing else, so a handshake with it
    /// completes only if the other side negotiated that group.
    pub fn post_quantum_only() -> Arc<CryptoProvider> {
        Arc::new(CryptoProvider {
            kx_groups: vec![X25519MLKEM768],
            ..CryptoProvider::clone(&crypto_provider())
        })
    }

    /// The group the server's last key exchange completed in.
    #[derive(Clone, Debug, Default)]
    pub struct Negotiated(Arc<Mutex<Option<NamedGroup>>>);

    impl Negotiated {
        pub fn group(&self) -> Option<NamedGroup> {
            *self.0.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    #[derive(Debug)]
    struct Recorded {
        inner: &'static dyn SupportedKxGroup,
        negotiated: Negotiated,
    }

    impl SupportedKxGroup for Recorded {
        fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
            self.inner.start()
        }

        fn start_and_complete(&self, peer_pub_key: &[u8]) -> Result<CompletedKeyExchange, Error> {
            let completed = self.inner.start_and_complete(peer_pub_key)?;
            *self
                .negotiated
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(self.inner.name());
            Ok(completed)
        }

        fn name(&self) -> NamedGroup {
            self.inner.name()
        }

        fn usable_for_version(&self, version: ProtocolVersion) -> bool {
            self.inner.usable_for_version(version)
        }
    }

    /// `provider` for a server, with each key exchange recording its group. Leaks one small
    /// wrapper per group, since rustls takes groups as `'static`.
    pub fn recording(provider: &CryptoProvider) -> (Arc<CryptoProvider>, Negotiated) {
        let negotiated = Negotiated::default();
        let kx_groups = provider
            .kx_groups
            .iter()
            .map(|&inner| -> &'static dyn SupportedKxGroup {
                Box::leak(Box::new(Recorded {
                    inner,
                    negotiated: negotiated.clone(),
                }))
            })
            .collect();
        let provider = CryptoProvider {
            kx_groups,
            ..provider.clone()
        };
        (Arc::new(provider), negotiated)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rcgen::generate_simple_self_signed;
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
    use rustls::{
        ClientConfig, ClientConnection, Connection, NamedGroup, RootCertStore, ServerConfig,
        ServerConnection,
    };
    use test_case::test_case;

    use super::crypto_provider;
    use super::testing::{classical, post_quantum_only, recording};

    const HOST: &str = "device.caudra.test";

    /// Handshakes in memory and answers the group each side agreed on, and the one the
    /// server's key exchange recorded.
    fn handshake(
        client: Arc<CryptoProvider>,
        server: Arc<CryptoProvider>,
    ) -> [Option<NamedGroup>; 3] {
        let certificate = generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certificate.signing_key.serialize_der(),
        ));
        let (server, negotiated) = recording(&server);
        let server = ServerConfig::builder_with_provider(server)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.cert.der().clone()], key)
            .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.cert.der().clone()).unwrap();
        let client = ClientConfig::builder_with_provider(client)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut client = Connection::from(
            ClientConnection::new(Arc::new(client), ServerName::try_from(HOST).unwrap()).unwrap(),
        );
        let mut server = Connection::from(ServerConnection::new(Arc::new(server)).unwrap());
        while client.is_handshaking() || server.is_handshaking() {
            let mut flight = Vec::new();
            client.write_tls(&mut flight).unwrap();
            server.read_tls(&mut flight.as_slice()).unwrap();
            server.process_new_packets().unwrap();
            flight.clear();
            server.write_tls(&mut flight).unwrap();
            client.read_tls(&mut flight.as_slice()).unwrap();
            client.process_new_packets().unwrap();
        }
        let agreed = |side: &Connection| side.negotiated_key_exchange_group().map(|kx| kx.name());
        [agreed(&client), agreed(&server), negotiated.group()]
    }

    #[test_case(crypto_provider(), crypto_provider(), NamedGroup::X25519MLKEM768 ; "both_upgraded")]
    #[test_case(crypto_provider(), classical(), NamedGroup::secp384r1 ; "classical_server")]
    #[test_case(classical(), crypto_provider(), NamedGroup::X25519 ; "classical_client")]
    #[test_case(post_quantum_only(), crypto_provider(), NamedGroup::X25519MLKEM768 ; "post_quantum_only_client")]
    #[test_case(crypto_provider(), post_quantum_only(), NamedGroup::X25519MLKEM768 ; "post_quantum_only_server")]
    fn handshake_agrees_on(
        client: Arc<CryptoProvider>,
        server: Arc<CryptoProvider>,
        group: NamedGroup,
    ) {
        assert_eq!(handshake(client, server), [Some(group); 3]);
    }
}
