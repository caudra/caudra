//! The device's TLS certificates: a self-signed one from the moment connect
//! starts, then one the relay orders from a CA for a CSR, renewed inside the
//! CA's window. Each names only `*.<device host>`, which covers the secret
//! address below the host without naming it. The TLS key never leaves the
//! device, and a certificate kept across restarts is never ordered again while
//! it is good, because the CA limits how often a name may be ordered.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, PoisonError, RwLock};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_connect::api::{CertificateOrder, CertificateState, CertificateStatus, ErrorCode};
use caudra_connect::label::wildcard;
use caudra_connect::{ConnectError, RelayClient};
use caudra_proxy::tls::crypto_provider;
use caudra_storage::private_file::PrivateFileError;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PublicKeyData};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::extensions::{GeneralName, ParsedExtension};
use x509_parser::parse_x509_certificate;
use x509_parser::prelude::FromDer;

use super::ConnectFailure;
use super::store::{PendingOrder, SelfSigned, Store, StoredCertificate};
use super::transparency::spki_hash;

const NO_CHAIN: &str = "the relay issued a certificate without its chain";
const BAD_CHAIN: &str = "the certificate chain the relay issued does not parse";
const NO_REASON: &str = "the relay gave no reason";
const OTHER_NAME: &str =
    "the certificate the relay issued is not for the wildcard below this device's host alone";
const OTHER_KEY: &str = "the relay answered the order in flight with a certificate for another key";
/// Far more keys than years of renewals make. Dropping older ones marks a
/// loss, so a certificate for one is held back rather than flagged.
pub(crate) const MAX_KEYS: usize = 512;

/// The relay calls the certificate manager makes, so tests can stand in for
/// the relay.
pub(crate) trait Relay: Send + Sync {
    fn order_certificate(
        &self,
        order: &CertificateOrder,
    ) -> impl Future<Output = Result<CertificateStatus, ConnectError>> + Send;

    fn certificate(&self) -> impl Future<Output = Result<CertificateStatus, ConnectError>> + Send;
}

impl Relay for RelayClient {
    fn order_certificate(
        &self,
        order: &CertificateOrder,
    ) -> impl Future<Output = Result<CertificateStatus, ConnectError>> + Send {
        RelayClient::order_certificate(self, order)
    }

    fn certificate(&self) -> impl Future<Output = Result<CertificateStatus, ConnectError>> + Send {
        RelayClient::certificate(self)
    }
}

/// What the TLS acceptor presents: the CA certificate once there is one,
/// the self-signed one until then. Installing either takes effect on the
/// next handshake.
#[derive(Default)]
pub(crate) struct Certificates {
    current: RwLock<Option<Installed>>,
}

#[derive(Clone)]
struct Installed {
    key: Arc<CertifiedKey>,
    /// Unix seconds; `None` for the self-signed certificate.
    valid_until: Option<u64>,
}

impl fmt::Debug for Certificates {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Certificates")
            .field("valid_until", &self.valid_until())
            .finish()
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.read()
            .as_ref()
            .map(|installed| Arc::clone(&installed.key))
    }
}

impl Certificates {
    /// When the CA certificate presented now expires, in unix seconds.
    pub(crate) fn valid_until(&self) -> Option<u64> {
        self.read()
            .as_ref()
            .and_then(|installed| installed.valid_until)
    }

    /// Presents `certificate` from the next handshake on.
    pub(crate) fn install(&self, certificate: &StoredCertificate) -> Result<(), ConnectFailure> {
        let key = certified_key(&certificate.chain_pem, &certificate.key_pem)?;
        self.set(Some(Installed {
            key,
            valid_until: Some(certificate.not_after),
        }));
        Ok(())
    }

    /// Presents `certificate` until a CA certificate is installed.
    pub(crate) fn install_self_signed(
        &self,
        certificate: &SelfSigned,
    ) -> Result<(), ConnectFailure> {
        let key = certified_key(&certificate.cert_pem, &certificate.key_pem)?;
        let mut current = self.write();
        if current
            .as_ref()
            .is_none_or(|installed| installed.valid_until.is_none())
        {
            *current = Some(Installed {
                key,
                valid_until: None,
            });
        }
        Ok(())
    }

    pub(crate) fn clear(&self) {
        self.set(None);
    }

    fn set(&self, installed: Option<Installed>) {
        *self.write() = installed;
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Option<Installed>> {
        self.current.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Option<Installed>> {
        self.current.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The self-signed certificate for the wildcard below `host`, made and kept
/// the first time.
pub(crate) fn self_signed(store: &Store, host: &str) -> Result<SelfSigned, ConnectFailure> {
    let name = wildcard(host);
    if let Some(kept) = store.self_signed()?.filter(|kept| kept.host == name) {
        return Ok(kept);
    }
    let key = KeyPair::generate()?;
    let certificate = params(&name)?.self_signed(&key)?;
    let made = SelfSigned {
        host: name,
        key_pem: key.serialize_pem(),
        cert_pem: certificate.pem(),
    };
    store.save_self_signed(&made)?;
    Ok(made)
}

/// The SPKI hashes of every TLS key the device made for a CA certificate:
/// the key history, and the keys of the kept certificate and order, which a
/// history that could not be saved may lack. A history that does not read
/// is an error, so the watch reports an unknown state rather than flag the
/// device's own certificates.
pub(crate) fn known_keys(store: &Store) -> Result<Vec<String>, ConnectFailure> {
    read_known_keys(store, || {})
}

/// Reads the order, then the certificate, then the history, calling
/// `between` after each of the first two. A key only moves the other way,
/// and each move writes where the key goes before it leaves, so a move
/// between two reads never hides a key.
fn read_known_keys(
    store: &Store,
    mut between: impl FnMut(),
) -> Result<Vec<String>, ConnectFailure> {
    let order = store.order()?.map(|order| order.key_pem);
    between();
    let certificate = store.certificate()?.map(|kept| kept.key_pem);
    between();
    let mut keys = store.key_history()?.unwrap_or_default();
    for hash in certificate
        .into_iter()
        .chain(order)
        .filter_map(|pem| KeyPair::from_pem(&pem).ok())
        .map(|key| spki_hash(&key.subject_public_key_info()))
    {
        if !keys.contains(&hash) {
            keys.push(hash);
        }
    }
    Ok(keys)
}

/// Adds the keys of the kept certificate and order to the key history. A
/// history that does not load is set aside and rebuilt from them. Past
/// [`MAX_KEYS`], the oldest are dropped once the loss is marked, and kept
/// when it cannot be, so a renewal never waits on the mark.
pub(crate) fn record_keys(store: &Store, now: u64) -> Result<(), ConnectFailure> {
    set_aside_unreadable_key_history(store, now)?;
    let recorded = store.key_history()?.map_or(0, |keys| keys.len());
    let mut keys = known_keys(store)?;
    if keys.len() == recorded {
        return Ok(());
    }
    let excess = keys.len().saturating_sub(MAX_KEYS);
    if excess > 0 {
        match mark_keys_lost(store, now) {
            Ok(()) => drop(keys.drain(..excess)),
            Err(error) => {
                tracing::warn!(%error, "could not mark the oldest TLS keys as lost, so the key history keeps them past its cap");
            }
        }
    }
    store.save_key_history(&keys)
}

/// Moves a key history that does not parse or outgrew its limit aside. It
/// may have held keys of older certificates, so the loss is marked first,
/// and a history whose loss cannot be marked stays where it is.
pub(crate) fn set_aside_unreadable_key_history(
    store: &Store,
    now: u64,
) -> Result<(), ConnectFailure> {
    if let Err(
        error @ (ConnectFailure::Corrupt(_) | ConnectFailure::Storage(PrivateFileError::TooLarge)),
    ) = store.key_history()
    {
        tracing::warn!(%error, "the TLS key history does not load, so it is set aside and rebuilt from the kept keys");
        mark_keys_lost(store, now)?;
        store.set_aside_key_history()?;
    }
    Ok(())
}

/// Records that the key history lost keys at `now`, so the watch holds back
/// alerts for certificates with unknown keys issued by then.
fn mark_keys_lost(store: &Store, now: u64) -> Result<(), ConnectFailure> {
    let marked = store.keys_lost_at().ok().flatten().unwrap_or(0);
    store.save_keys_lost_at(now.max(marked))
}

/// When the key history last lost keys. A record that does not load counts
/// as a loss at `now` and is written again.
pub(crate) fn keys_lost_at(store: &Store, now: u64) -> Result<Option<u64>, ConnectFailure> {
    match store.keys_lost_at() {
        Err(error) => {
            tracing::warn!(%error, "the record of lost TLS keys does not load, so it counts as a loss now");
            store.save_keys_lost_at(now)?;
            Ok(Some(now))
        }
        lost_at => lost_at,
    }
}

/// `name` as the only name and the common name, since the relay refuses a
/// CSR with any other, such as rcgen's default.
fn params(name: &str) -> Result<CertificateParams, rcgen::Error> {
    let mut params = CertificateParams::new(vec![name.to_owned()])?;
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, name);
    params.distinguished_name = distinguished;
    Ok(params)
}

/// Whether `certificate` names `*.<host>` and nothing else. A device
/// registered before labels kept one for its bare host, which no client
/// reaches any more.
pub(crate) fn names_only_the_wildcard(certificate: &StoredCertificate, host: &str) -> bool {
    Leaf::parse(&certificate.chain_pem).is_ok_and(|leaf| leaf.names_only(&wildcard(host)))
}

/// Whether the CSR of `order` names `wanted` and nothing else.
fn orders_only(order: &PendingOrder, wanted: &str) -> bool {
    let Ok(der) = URL_SAFE_NO_PAD.decode(&order.csr) else {
        return false;
    };
    let Ok((_, request)) = X509CertificationRequest::from_der(&der) else {
        return false;
    };
    let names: Vec<&GeneralName<'_>> = request
        .requested_extensions()
        .into_iter()
        .flatten()
        .filter_map(|extension| match extension {
            ParsedExtension::SubjectAlternativeName(names) => Some(&names.general_names),
            _ => None,
        })
        .flatten()
        .collect();
    matches!(names.as_slice(), [GeneralName::DNSName(name)] if name.eq_ignore_ascii_case(wanted))
}

fn certified_key(chain_pem: &str, key_pem: &str) -> Result<Arc<CertifiedKey>, ConnectFailure> {
    let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ConnectFailure::Certificate(BAD_CHAIN))?;
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|_| ConnectFailure::Certificate(BAD_CHAIN))?;
    let provider = crypto_provider();
    Ok(Arc::new(CertifiedKey::from_der(chain, key, &provider)?))
}

/// What the manager does next.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Advance again soon: ask after the order in flight, or send a new one.
    Poll,
    /// Look again at this unix second, when the certificate is due.
    At(u64),
}

/// Keeps a CA certificate for `*.<host>` in `store`, installed in `certificates`.
pub(crate) struct CertificateManager<'a, R> {
    pub relay: &'a R,
    pub store: &'a Store,
    pub certificates: &'a Certificates,
    pub host: &'a str,
}

impl<R: Relay> CertificateManager<'_, R> {
    /// Installs the certificate kept, and when none is good or it is due,
    /// orders one or asks after the order in flight. An order kept from
    /// before labels names the bare host, which the relay refuses, so it is
    /// dropped for a new one.
    pub(crate) async fn advance(&self, now: u64) -> Result<Next, ConnectFailure> {
        if let Some(order) = self.store.order()? {
            if orders_only(&order, &wildcard(self.host)) {
                return self.poll(order, now).await;
            }
            self.drop_order(now)?;
        }
        let kept = self
            .store
            .certificate()?
            .filter(|kept| names_only_the_wildcard(kept, self.host));
        let replaces = match kept {
            None => None,
            Some(kept) => {
                if self.certificates.valid_until() != Some(kept.not_after) && now < kept.not_after {
                    self.certificates.install(&kept)?;
                }
                match kept.due(now) {
                    true => kept.cert_id,
                    false if self.revoked(&kept, now).await? => None,
                    false => return Ok(Next::At(kept.renew_at())),
                }
            }
        };
        self.order(replaces, now).await
    }

    /// Whether the relay revoked the kept certificate, which is then dropped
    /// so a fresh order replaces nothing. A relay that does not answer leaves
    /// it kept.
    async fn revoked(&self, kept: &StoredCertificate, now: u64) -> Result<bool, ConnectFailure> {
        let status = match self.relay.certificate().await {
            Ok(status) => status,
            Err(error @ ConnectError::Suspended { .. }) => return Err(error.into()),
            Err(_) => return Ok(false),
        };
        let revoked = status.state == CertificateState::Revoked && status.cert_id == kept.cert_id;
        if revoked {
            self.drop_revoked(now)?;
        }
        Ok(revoked)
    }

    /// Forgets the revoked certificate and any order for it, so the next
    /// advance orders with a fresh key. The revoked one stays presented
    /// until its replacement is installed.
    fn drop_revoked(&self, now: u64) -> Result<(), ConnectFailure> {
        self.release_keys(now)?;
        self.store.save_certificate(None)?;
        self.store.save_order(None)
    }

    fn drop_order(&self, now: u64) -> Result<(), ConnectFailure> {
        self.release_keys(now)?;
        self.store.save_order(None)
    }

    /// Records the keys of the kept certificate and order before one of them
    /// leaves the store. When the history cannot take them, the loss is
    /// marked, so the transparency watch holds back rather than flag a
    /// certificate of the device's own.
    fn release_keys(&self, now: u64) -> Result<(), ConnectFailure> {
        if let Err(error) = record_keys(self.store, now) {
            tracing::warn!(%error, "could not record the TLS keys leaving the connect state, so the transparency watch holds back alerts for certificates issued until now");
            mark_keys_lost(self.store, now)?;
        }
        Ok(())
    }

    /// Orders with a fresh key, which the CSR's only name is `*.<host>` for.
    /// The order is kept and its key joins the key history before it is
    /// sent, so a restart never orders twice and the transparency watch knows
    /// the certificate as the device's own even when its answer is lost. A
    /// history that cannot take the key never stops a renewal, since the
    /// key is recorded again before it leaves the store.
    async fn order(&self, replaces: Option<String>, now: u64) -> Result<Next, ConnectFailure> {
        let key = KeyPair::generate()?;
        let csr = params(&wildcard(self.host))?.serialize_request(&key)?;
        let order = PendingOrder {
            key_pem: key.serialize_pem(),
            csr: URL_SAFE_NO_PAD.encode(csr.der()),
            replaces,
            submitted: false,
        };
        self.store.save_order(Some(&order))?;
        if let Err(error) = record_keys(self.store, now) {
            tracing::warn!(%error, "could not add the new TLS key to the key history, ordering anyway");
        }
        self.submit(order, now).await
    }

    /// Sends `order`. The relay refuses a second order while one is in
    /// flight, which an order sent before a crash may be, so that one is
    /// polled for rather than sent again. A key the relay saw before may be
    /// this order's own, issued while its answer was lost, so the certificate
    /// is adopted when it holds the key. Otherwise an order the relay refuses
    /// for its key or its `replaces` is dropped, so the next advance orders
    /// anew with a fresh key. Any other refusal keeps the order to send again
    /// after the caller backs off.
    async fn submit(&self, mut order: PendingOrder, now: u64) -> Result<Next, ConnectFailure> {
        let request = CertificateOrder {
            csr: order.csr.clone(),
            replaces: order.replaces.clone(),
        };
        let status = match self.relay.order_certificate(&request).await {
            Err(ConnectError::Api {
                code: ErrorCode::OrderPending,
                ..
            }) => None,
            Err(ConnectError::Api {
                code: ErrorCode::KeyReused,
                ..
            }) => {
                if let Some(current) = self.issued_for(&order).await? {
                    return self.settle(order, current, now);
                }
                self.drop_order(now)?;
                return Ok(Next::Poll);
            }
            Err(ConnectError::Api {
                code: ErrorCode::NotCurrent,
                ..
            }) => {
                self.forget_replaced()?;
                self.drop_order(now)?;
                return Ok(Next::Poll);
            }
            Err(ConnectError::Api {
                code: ErrorCode::CertificateRevoked,
                ..
            }) => {
                self.drop_revoked(now)?;
                return Ok(Next::Poll);
            }
            status => Some(status?),
        };
        order.submitted = true;
        self.store.save_order(Some(&order))?;
        match status {
            Some(status) => self.settle(order, status, now),
            None => Ok(Next::Poll),
        }
    }

    /// The relay's current certificate for this device, when it was issued
    /// for `order`'s key.
    async fn issued_for(
        &self,
        order: &PendingOrder,
    ) -> Result<Option<CertificateStatus>, ConnectFailure> {
        let status = match self.relay.certificate().await {
            Err(ConnectError::Api {
                code: ErrorCode::NoCertificate,
                ..
            }) => return Ok(None),
            status => status?,
        };
        let Some(chain_pem) = status
            .chain_pem
            .as_deref()
            .filter(|_| status.state == CertificateState::Issued)
        else {
            return Ok(None);
        };
        let key = KeyPair::from_pem(&order.key_pem)?;
        Ok((Leaf::parse(chain_pem)?.public_key == key.subject_public_key_info()).then_some(status))
    }

    /// The relay no longer counts the kept certificate as current, so the
    /// next order renews nothing and is a new one.
    fn forget_replaced(&self) -> Result<(), ConnectFailure> {
        if let Some(kept) = self.store.certificate()? {
            self.store.save_certificate(Some(&StoredCertificate {
                cert_id: None,
                ..kept
            }))?;
        }
        Ok(())
    }

    async fn poll(&self, order: PendingOrder, now: u64) -> Result<Next, ConnectFailure> {
        if !order.submitted {
            return self.submit(order, now).await;
        }
        let status = self.relay.certificate().await?;
        self.settle(order, status, now)
    }

    /// Keeps and installs the certificate the relay issued for `order`'s key,
    /// as long as `*.<host>` is its only name. A certificate for another key or
    /// another name means the relay misbehaves, so the caller waits long
    /// before it asks again. The order is kept for another key and dropped
    /// for another name.
    fn settle(
        &self,
        order: PendingOrder,
        status: CertificateStatus,
        now: u64,
    ) -> Result<Next, ConnectFailure> {
        match status.state {
            CertificateState::Pending | CertificateState::Unknown => Ok(Next::Poll),
            CertificateState::Revoked => {
                self.drop_revoked(now)?;
                Ok(Next::Poll)
            }
            CertificateState::Failed => {
                self.drop_order(now)?;
                Err(ConnectFailure::Refused(
                    status.error.unwrap_or_else(|| NO_REASON.to_owned()),
                ))
            }
            CertificateState::Issued => {
                let chain_pem = status
                    .chain_pem
                    .ok_or(ConnectFailure::Certificate(NO_CHAIN))?;
                let leaf = Leaf::parse(&chain_pem)?;
                let key = KeyPair::from_pem(&order.key_pem)?;
                if leaf.public_key != key.subject_public_key_info() {
                    return Err(ConnectFailure::Mismatch(OTHER_KEY));
                }
                if !leaf.names_only(&wildcard(self.host)) {
                    self.drop_order(now)?;
                    return Err(ConnectFailure::Mismatch(OTHER_NAME));
                }
                let issued = StoredCertificate {
                    key_pem: order.key_pem,
                    chain_pem,
                    cert_id: status.cert_id,
                    not_before: leaf.not_before,
                    not_after: leaf.not_after,
                    renewal: status.renewal,
                };
                if self.store.certificate()?.is_some() {
                    self.release_keys(now)?;
                }
                self.store.save_certificate(Some(&issued))?;
                self.store.save_order(None)?;
                self.certificates.install(&issued)?;
                Ok(Next::At(issued.renew_at()))
            }
        }
    }
}

/// What the manager reads of the first certificate of a chain.
struct Leaf {
    public_key: Vec<u8>,
    /// Every subject alternative name, a name of another kind as `None`.
    names: Vec<Option<String>>,
    not_before: u64,
    not_after: u64,
}

impl Leaf {
    fn parse(chain_pem: &str) -> Result<Self, ConnectFailure> {
        let bad = || ConnectFailure::Certificate(BAD_CHAIN);
        let der = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
            .next()
            .ok_or(ConnectFailure::Certificate(NO_CHAIN))?
            .map_err(|_| bad())?;
        let (_, leaf) = parse_x509_certificate(&der).map_err(|_| bad())?;
        let seconds = |time: i64| u64::try_from(time).map_err(|_| bad());
        let names = leaf
            .subject_alternative_name()
            .map_err(|_| bad())?
            .map(|extension| {
                extension
                    .value
                    .general_names
                    .iter()
                    .map(|name| match name {
                        GeneralName::DNSName(name) => Some((*name).to_owned()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            public_key: leaf.public_key().raw.to_vec(),
            names,
            not_before: seconds(leaf.validity().not_before.timestamp())?,
            not_after: seconds(leaf.validity().not_after.timestamp())?,
        })
    }

    fn names_only(&self, wanted: &str) -> bool {
        matches!(self.names.as_slice(), [Some(name)] if name.eq_ignore_ascii_case(wanted))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr};
    use std::slice;
    use std::sync::Mutex;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_connect::ConnectError;
    use caudra_connect::api::{
        CertificateOrder, CertificateState, CertificateStatus, ErrorCode, RenewalWindow,
        SuspensionReason,
    };
    use rcgen::{
        BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
        DnType, DnValue, IsCa, Issuer, KeyPair, PublicKeyData, SanType, date_time_ymd,
    };
    use rustls::pki_types::CertificateSigningRequestDer;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::{
        CertificateManager, Certificates, Next, OTHER_KEY, OTHER_NAME, Relay, known_keys,
        names_only_the_wildcard, read_known_keys, self_signed,
    };
    use crate::connect::store::{
        CONNECT_DIRECTORY, KEYS_FILE, KEYS_LOST_FILE, PendingOrder, Store, StoredCertificate,
        private_state,
    };
    use crate::connect::transparency::{check_log, keys_lost, spki_hash};
    use crate::connect::{Connect, ConnectFailure, RelayNetwork};
    use caudra_config::ConnectConfig;

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const WILDCARD_HOST: &str = "*.quiet-otter-7f3k.d.caudra.net";
    const OTHER_HOST: &str = "loud-heron-2q9z.d.caudra.net";
    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const FIRST_ID: &str = "first-certificate";
    const RENEWED_ID: &str = "renewed-certificate";
    /// 2027-01-01 and 2027-04-01, the validity [`CertificateAuthority`] gives.
    const NOT_BEFORE: u64 = 1_798_761_600;
    const NOT_AFTER: u64 = 1_806_537_600;
    const WINDOW_START: u64 = 1_804_000_000;
    const BEFORE_WINDOW: u64 = WINDOW_START - 1;
    /// 31 days after [`NOT_AFTER`].
    const LONG_EXPIRED: u64 = NOT_AFTER + 31 * 24 * 60 * 60;
    const NO_MORE_ANSWERS: &str = "the test relay has no more answers";
    const ORDER_REFUSED: &str = "rate limited";
    const ORDER_IN_FLIGHT: &str = "an order is pending";
    const CONFLICT: u16 = 409;
    const NOT_FOUND: u16 = 404;
    const TOO_MANY_REQUESTS: u16 = 429;
    const ABUSE_CONTACT: &str = "abuse@caudra.ai";
    const SUSPENDED_MESSAGE: &str = "Device suspended";

    /// A CA that signs whatever CSR it is handed.
    struct CertificateAuthority {
        issuer: Issuer<'static, KeyPair>,
    }

    impl CertificateAuthority {
        fn new() -> Self {
            let mut params = CertificateParams::new(Vec::new()).unwrap();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            Self {
                issuer: Issuer::new(params, KeyPair::generate().unwrap()),
            }
        }

        /// Signs the CSR's key for the CSR's names, or for `names` instead.
        fn sign(&self, csr_b64: &str, names: Option<Names>) -> String {
            let der = CertificateSigningRequestDer::from(URL_SAFE_NO_PAD.decode(csr_b64).unwrap());
            let mut request = CertificateSigningRequestParams::from_der(&der).unwrap();
            request.params.not_before = date_time_ymd(2027, 1, 1);
            request.params.not_after = date_time_ymd(2027, 4, 1);
            if let Some(names) = names {
                request.params.subject_alt_names = names.sans();
            }
            request.signed_by(&self.issuer).unwrap().pem()
        }
    }

    /// Names a CA might put on a certificate other than the wildcard below the
    /// host alone.
    #[derive(Clone, Copy, Debug)]
    enum Names {
        WildcardAndAnother,
        Another,
        WildcardAndAddress,
        BareHost,
        WildcardAndBareHost,
    }

    impl Names {
        fn sans(self) -> Vec<SanType> {
            let dns = |name: &str| SanType::DnsName(name.try_into().unwrap());
            match self {
                Self::WildcardAndAnother => vec![dns(WILDCARD_HOST), dns(OTHER_HOST)],
                Self::Another => vec![dns(OTHER_HOST)],
                Self::WildcardAndAddress => {
                    vec![dns(WILDCARD_HOST), SanType::IpAddress(LOOPBACK)]
                }
                Self::BareHost => vec![dns(HOST)],
                Self::WildcardAndBareHost => vec![dns(WILDCARD_HOST), dns(HOST)],
            }
        }
    }

    /// What the fake relay answers an order: issue at once, or later.
    #[derive(Clone, Copy)]
    enum Answer {
        Issue,
        /// Issues the CSR's key under other names.
        IssueNaming(Names),
        /// The certificate issued last, revoked.
        Revoked,
        /// Issues, then loses the answer on the way back.
        IssueLost,
        /// The certificate issued last.
        Current,
        Pending,
        /// A state from a newer relay.
        Unknown,
        Refuse,
        /// An API error with this status and code.
        Error(u16, ErrorCode),
        Suspended,
    }

    /// A relay that answers each call from a script and records the orders.
    struct FakeRelay {
        authority: CertificateAuthority,
        answers: Mutex<VecDeque<Answer>>,
        orders: Mutex<Vec<CertificateOrder>>,
        /// The chain issued last, which `certificate()` hands back.
        issued: Mutex<Option<(String, String)>>,
    }

    impl FakeRelay {
        fn new(answers: &[Answer]) -> Self {
            Self {
                authority: CertificateAuthority::new(),
                answers: Mutex::new(answers.iter().copied().collect()),
                orders: Mutex::default(),
                issued: Mutex::default(),
            }
        }

        fn orders(&self) -> Vec<CertificateOrder> {
            self.orders.lock().unwrap().clone()
        }

        fn answer(&self) -> Result<CertificateStatus, ConnectError> {
            let answer = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(ConnectError::Protocol(NO_MORE_ANSWERS))?;
            let last_csr = self.orders().last().map(|order| order.csr.clone());
            Ok(match answer {
                Answer::Suspended => {
                    return Err(ConnectError::Suspended {
                        reason: SuspensionReason::Phishing,
                        contact: ABUSE_CONTACT.into(),
                        message: SUSPENDED_MESSAGE.into(),
                    });
                }
                Answer::Error(status, code) => {
                    return Err(ConnectError::Api {
                        status,
                        code,
                        message: ORDER_IN_FLIGHT.to_owned(),
                    });
                }
                Answer::Pending => status(CertificateState::Pending, None),
                Answer::Unknown => status(CertificateState::Unknown, None),
                Answer::Refuse => CertificateStatus {
                    error: Some(ORDER_REFUSED.to_owned()),
                    ..status(CertificateState::Failed, None)
                },
                Answer::Current => status(
                    CertificateState::Issued,
                    self.issued.lock().unwrap().clone(),
                ),
                Answer::Revoked => status(
                    CertificateState::Revoked,
                    self.issued.lock().unwrap().clone(),
                ),
                Answer::Issue | Answer::IssueLost | Answer::IssueNaming(_) => {
                    let id = if self.orders().len() > 1 {
                        RENEWED_ID
                    } else {
                        FIRST_ID
                    };
                    let names = match answer {
                        Answer::IssueNaming(names) => Some(names),
                        _ => None,
                    };
                    let chain = self.authority.sign(&last_csr.unwrap(), names);
                    *self.issued.lock().unwrap() = Some((chain.clone(), id.to_owned()));
                    if matches!(answer, Answer::IssueLost) {
                        return Err(ConnectError::Closed);
                    }
                    status(CertificateState::Issued, Some((chain, id.to_owned())))
                }
            })
        }
    }

    fn status(state: CertificateState, issued: Option<(String, String)>) -> CertificateStatus {
        let (chain_pem, cert_id) = issued.unzip();
        CertificateStatus {
            state,
            renewal: chain_pem.as_ref().map(|_| RenewalWindow {
                start: WINDOW_START,
                end: NOT_AFTER,
            }),
            chain_pem,
            cert_id,
            error: None,
        }
    }

    #[test_case(None; "order")]
    #[test_case(Some(Answer::Pending); "pending_poll")]
    #[test_case(Some(Answer::Issue); "revocation_check")]
    #[tokio::test]
    async fn suspension_propagates_without_discarding_kept_state(first: Option<Answer>) {
        let directory = private_state();
        let store = Store::new(directory.path());
        let answers: Vec<_> = first.into_iter().chain([Answer::Suspended]).collect();
        let relay = FakeRelay::new(&answers);
        let certificates = Certificates::default();
        let manager = CertificateManager {
            relay: &relay,
            store: &store,
            certificates: &certificates,
            host: HOST,
        };
        if first.is_some() {
            manager.advance(NOT_BEFORE).await.unwrap();
        }
        let certificate = store.certificate().unwrap();
        let order = store.order().unwrap();
        let error = manager.advance(NOT_BEFORE).await.unwrap_err();
        assert!(matches!(
            error,
            ConnectFailure::Relay(ConnectError::Suspended { .. })
        ));
        assert_eq!(store.certificate().unwrap(), certificate);
        if first.is_some() {
            assert_eq!(store.order().unwrap(), order);
        }
        assert_eq!(relay.orders().len(), 1);
    }

    impl Relay for FakeRelay {
        async fn order_certificate(
            &self,
            order: &CertificateOrder,
        ) -> Result<CertificateStatus, ConnectError> {
            self.orders.lock().unwrap().push(order.clone());
            self.answer()
        }

        async fn certificate(&self) -> Result<CertificateStatus, ConnectError> {
            self.answer()
        }
    }

    struct Fixture {
        _state: TempDir,
        store: Store,
        certificates: Certificates,
    }

    impl Fixture {
        fn new() -> Self {
            let state = private_state();
            Self {
                store: Store::new(state.path()),
                _state: state,
                certificates: Certificates::default(),
            }
        }

        /// The manager as it starts again over the same state.
        fn restart(&mut self) {
            self.certificates = Certificates::default();
        }

        async fn advance(&self, relay: &FakeRelay, now: u64) -> Result<Next, ConnectFailure> {
            CertificateManager {
                relay,
                store: &self.store,
                certificates: &self.certificates,
                host: HOST,
            }
            .advance(now)
            .await
        }

        fn presented(&self) -> Vec<u8> {
            self.certificates
                .current
                .read()
                .unwrap()
                .as_ref()
                .unwrap()
                .key
                .cert[0]
                .to_vec()
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn the_first_order_asks_for_the_wildcard_below_the_host_alone() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Issue]);

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        let orders = relay.orders();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].replaces, None);
        let der =
            CertificateSigningRequestDer::from(URL_SAFE_NO_PAD.decode(&orders[0].csr).unwrap());
        let request = CertificateSigningRequestParams::from_der(&der).unwrap();
        assert_eq!(
            request.params.subject_alt_names,
            [SanType::DnsName(WILDCARD_HOST.try_into().unwrap())]
        );
        let names: Vec<(&DnType, &DnValue)> = request.params.distinguished_name.iter().collect();
        assert_eq!(
            names,
            [(
                &DnType::CommonName,
                &DnValue::Utf8String(WILDCARD_HOST.to_owned())
            )]
        );
        assert_eq!(fixture.certificates.valid_until(), Some(NOT_AFTER));
    }

    #[test]
    fn an_order_the_relay_holds_already_is_polled_never_sent_again() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[
            Answer::Error(CONFLICT, ErrorCode::OrderPending),
            Answer::Issue,
        ]);
        assert_eq!(
            block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap(),
            Next::Poll
        );

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        assert_eq!(relay.orders().len(), 1);
    }

    #[test_case(&[Answer::Error(CONFLICT, ErrorCode::KeyReused), Answer::Current], Some(FIRST_ID) ; "key_reused")]
    #[test_case(&[Answer::Error(CONFLICT, ErrorCode::KeyReused), Answer::Error(NOT_FOUND, ErrorCode::NoCertificate)], Some(FIRST_ID) ; "key_reused_without_a_certificate")]
    #[test_case(&[Answer::Error(CONFLICT, ErrorCode::NotCurrent)], None ; "not_current")]
    fn a_refused_renewal_orders_again_with_a_fresh_key(refusal: &[Answer], replaces: Option<&str>) {
        let fixture = Fixture::new();
        let answers: Vec<Answer> = [Answer::Issue]
            .into_iter()
            .chain(refusal.iter().copied())
            .chain([Answer::Issue])
            .collect();
        let relay = FakeRelay::new(&answers);
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(
            block_on(fixture.advance(&relay, WINDOW_START)).unwrap(),
            Next::Poll
        );
        assert!(fixture.store.order().unwrap().is_none());
        block_on(fixture.advance(&relay, WINDOW_START)).unwrap();

        let orders = relay.orders();
        assert_eq!(orders.len(), 3);
        assert_ne!(orders[2].csr, orders[1].csr);
        assert_eq!(orders[2].replaces.as_deref(), replaces);
    }

    #[test]
    fn a_certificate_issued_while_its_answer_was_lost_is_adopted() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[
            Answer::IssueLost,
            Answer::Error(CONFLICT, ErrorCode::KeyReused),
            Answer::Current,
        ]);
        assert!(block_on(fixture.advance(&relay, NOT_BEFORE)).is_err());
        let order = fixture.store.order().unwrap().unwrap();

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        let orders = relay.orders();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[1].csr, orders[0].csr);
        let adopted = fixture.store.certificate().unwrap().unwrap();
        assert_eq!(adopted.key_pem, order.key_pem);
        assert_eq!(adopted.cert_id.as_deref(), Some(FIRST_ID));
        assert!(fixture.store.order().unwrap().is_none());
        assert_eq!(fixture.certificates.valid_until(), Some(NOT_AFTER));
    }

    #[test_case(CONFLICT, ErrorCode::TooEarly ; "too_early")]
    #[test_case(TOO_MANY_REQUESTS, ErrorCode::IssuanceBudget ; "issuance_budget")]
    fn a_deferred_order_is_kept_and_sent_again_after_backing_off(status: u16, code: ErrorCode) {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Error(status, code), Answer::Issue]);

        let error = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap_err();

        assert!(matches!(
            error,
            ConnectFailure::Relay(ConnectError::Api { code: read, .. }) if read == code
        ));
        let kept = fixture.store.order().unwrap().unwrap();
        assert!(!kept.submitted);
        assert_eq!(
            block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap(),
            Next::At(WINDOW_START)
        );
        let orders = relay.orders();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[1].csr, orders[0].csr);
    }

    #[test_case(&[] ; "relay_unreachable")]
    #[test_case(&[Answer::Current] ; "relay_reports_it_current")]
    fn a_kept_certificate_survives_a_restart_without_an_order(status: &[Answer]) {
        let mut fixture = Fixture::new();
        block_on(fixture.advance(&FakeRelay::new(&[Answer::Issue]), NOT_BEFORE)).unwrap();
        fixture.restart();
        let relay = FakeRelay::new(status);

        let next = block_on(fixture.advance(&relay, BEFORE_WINDOW)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        assert!(relay.orders().is_empty());
        assert_eq!(fixture.certificates.valid_until(), Some(NOT_AFTER));
    }

    #[test]
    fn an_unknown_state_keeps_the_order_in_flight_and_polls_again() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Unknown, Answer::Issue]);
        assert_eq!(
            block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap(),
            Next::Poll
        );
        assert!(fixture.store.order().unwrap().unwrap().submitted);

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        assert_eq!(relay.orders().len(), 1);
    }

    #[test]
    fn an_order_in_flight_is_polled_after_a_restart_never_ordered_again() {
        let mut fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Pending, Answer::Issue]);
        assert_eq!(
            block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap(),
            Next::Poll
        );
        fixture.restart();

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        assert_eq!(relay.orders().len(), 1);
    }

    #[test]
    fn renewal_inside_the_window_orders_with_a_new_key_and_replaces() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Issue, Answer::Issue]);
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
        let first = fixture.store.certificate().unwrap().unwrap();
        let presented = fixture.presented();

        let next = block_on(fixture.advance(&relay, WINDOW_START)).unwrap();

        let orders = relay.orders();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[1].replaces.as_deref(), Some(FIRST_ID));
        assert_ne!(orders[1].csr, orders[0].csr);
        let renewed = fixture.store.certificate().unwrap().unwrap();
        assert_eq!(renewed.cert_id.as_deref(), Some(RENEWED_ID));
        assert_ne!(renewed.key_pem, first.key_pem);
        assert_ne!(fixture.presented(), presented);
        assert_eq!(next, Next::At(WINDOW_START));
    }

    /// Each order's key joins the history before the relay sees the order,
    /// so a certificate whose answer was lost and the one a renewal replaced
    /// both stay the device's own. A device from before the history starts
    /// it from its kept certificate.
    #[test_case(false ; "kept_from_the_first_order")]
    #[test_case(true ; "seeded_from_the_kept_certificate")]
    fn every_ordered_key_stays_in_the_key_history(history_lost: bool) {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::IssueLost, Answer::Issue, Answer::Issue]);
        let hash =
            |pem: &str| spki_hash(&KeyPair::from_pem(pem).unwrap().subject_public_key_info());
        assert!(block_on(fixture.advance(&relay, NOT_BEFORE)).is_err());
        let first = hash(&fixture.store.order().unwrap().unwrap().key_pem);
        assert_eq!(known_keys(&fixture.store).unwrap(), slice::from_ref(&first));
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
        if history_lost {
            fs::remove_file(
                fixture
                    ._state
                    .path()
                    .join(CONNECT_DIRECTORY)
                    .join(KEYS_FILE),
            )
            .unwrap();
        }

        block_on(fixture.advance(&relay, WINDOW_START)).unwrap();

        let renewed = hash(&fixture.store.certificate().unwrap().unwrap().key_pem);
        assert_ne!(renewed, first);
        assert_eq!(known_keys(&fixture.store).unwrap(), [first, renewed]);
    }

    /// A history that takes no key across the first order and a renewal
    /// gets the loss marked before the renewal replaces the first
    /// certificate. The transparency watch then reads unknown rather than
    /// flag that certificate, until it has expired.
    #[test]
    fn a_key_the_history_never_took_reads_unknown_until_its_certificate_expired() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Issue, Answer::Issue]);
        fixture.store.fail_saving(KEYS_FILE, true);
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
        let first = fixture.store.certificate().unwrap().unwrap();
        block_on(fixture.advance(&relay, WINDOW_START)).unwrap();
        let renewed = fixture.store.certificate().unwrap().unwrap();
        assert_ne!(renewed.key_pem, first.key_pem);
        assert_eq!(fixture.store.keys_lost_at().unwrap(), Some(WINDOW_START));
        let connect = Connect::new(
            ConnectConfig::default(),
            RelayNetwork::default(),
            fixture._state.path(),
            None,
        );
        let logged = vec![first.chain_pem.into_bytes(), renewed.chain_pem.into_bytes()];

        let during = block_on(check_log(&connect, HOST, logged.clone(), WINDOW_START));
        let after = block_on(check_log(&connect, HOST, logged, LONG_EXPIRED));

        assert!(during.foreign.is_empty());
        assert_eq!(during.error, Some(keys_lost()));
        assert_eq!(during.checked_at, None);
        assert!(after.foreign.is_empty());
        assert_eq!(after.error, None);
    }

    /// A key that moves from the order to the certificate between two reads
    /// of the kept keys is still known, even when the history never took it.
    #[test_case(0 ; "after_the_order")]
    #[test_case(1 ; "after_the_certificate")]
    fn a_key_moving_between_reads_stays_known(pause: usize) {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::IssueLost, Answer::Issue]);
        fixture.store.fail_saving(KEYS_FILE, true);
        assert!(block_on(fixture.advance(&relay, NOT_BEFORE)).is_err());
        let ordered = fixture.store.order().unwrap().unwrap().key_pem;
        let mut reads = 0;

        let keys = read_known_keys(&fixture.store, || {
            if reads == pause {
                block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
            }
            reads += 1;
        })
        .unwrap();

        assert_eq!(fixture.store.order().unwrap(), None);
        assert_eq!(
            fixture.store.certificate().unwrap().unwrap().key_pem,
            ordered
        );
        let ordered = spki_hash(
            &KeyPair::from_pem(&ordered)
                .unwrap()
                .subject_public_key_info(),
        );
        assert!(keys.contains(&ordered));
    }

    /// A key that neither the history nor the incomplete mark can take
    /// stays kept: the renewal fails rather than replace its certificate.
    #[test]
    fn a_key_that_cannot_be_recorded_or_marked_stays_kept() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Issue, Answer::Issue]);
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
        let first = fixture.store.certificate().unwrap().unwrap();
        fixture.store.fail_saving(KEYS_FILE, true);
        fixture.store.fail_saving(KEYS_LOST_FILE, true);

        let renewal = block_on(fixture.advance(&relay, WINDOW_START));

        assert!(renewal.is_err());
        assert_eq!(fixture.store.certificate().unwrap(), Some(first));
    }

    #[test]
    fn a_certificate_for_another_key_answering_a_renewal_keeps_it_in_flight() {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::Issue, Answer::Pending]);
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
        block_on(fixture.advance(&relay, WINDOW_START)).unwrap();
        let previous = relay.issued.lock().unwrap().clone().unwrap();
        let polled = CertificateManager {
            relay: &relay,
            store: &fixture.store,
            certificates: &fixture.certificates,
            host: HOST,
        };
        let order = fixture.store.order().unwrap().unwrap();

        let error = polled
            .settle(
                order,
                status(CertificateState::Issued, Some(previous)),
                WINDOW_START,
            )
            .unwrap_err();

        assert!(matches!(error, ConnectFailure::Mismatch(reason) if reason == OTHER_KEY));
        assert!(fixture.store.order().unwrap().is_some());
    }

    #[test]
    fn the_resolver_swaps_from_self_signed_to_the_ca_certificate_in_place() {
        let fixture = Fixture::new();
        let made = self_signed(&fixture.store, HOST).unwrap();
        fixture.certificates.install_self_signed(&made).unwrap();
        let self_signed_der = fixture.presented();
        assert_eq!(fixture.certificates.valid_until(), None);

        block_on(fixture.advance(&FakeRelay::new(&[Answer::Issue]), NOT_BEFORE)).unwrap();

        assert_ne!(fixture.presented(), self_signed_der);
        assert_eq!(fixture.certificates.valid_until(), Some(NOT_AFTER));
        fixture.certificates.install_self_signed(&made).unwrap();
        assert_eq!(fixture.certificates.valid_until(), Some(NOT_AFTER));
    }

    #[test_case(&[Answer::Revoked], BEFORE_WINDOW, 1 ; "status")]
    #[test_case(&[Answer::Error(CONFLICT, ErrorCode::CertificateRevoked)], WINDOW_START, 2 ; "renewal_refused")]
    #[test_case(&[Answer::Pending, Answer::Revoked], WINDOW_START, 3 ; "renewal_in_flight")]
    fn a_revoked_certificate_is_replaced_with_a_fresh_key_that_replaces_nothing(
        revocation: &[Answer],
        now: u64,
        advances: usize,
    ) {
        let fixture = Fixture::new();
        let answers: Vec<Answer> = [Answer::Issue]
            .into_iter()
            .chain(revocation.iter().copied())
            .chain([Answer::Issue])
            .collect();
        let relay = FakeRelay::new(&answers);
        block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();
        let revoked = fixture.store.certificate().unwrap().unwrap();
        let presented = fixture.presented();

        let next = (0..advances)
            .map(|_| block_on(fixture.advance(&relay, now)).unwrap())
            .last();

        assert_eq!(next, Some(Next::At(WINDOW_START)));
        let orders = relay.orders();
        let fresh = orders.last().unwrap();
        assert_eq!(fresh.replaces, None);
        assert!(
            orders[..orders.len() - 1]
                .iter()
                .all(|order| order.csr != fresh.csr)
        );
        let replacement = fixture.store.certificate().unwrap().unwrap();
        assert_eq!(replacement.cert_id.as_deref(), Some(RENEWED_ID));
        assert_ne!(replacement.key_pem, revoked.key_pem);
        assert_ne!(fixture.presented(), presented);
    }

    #[test_case(Names::WildcardAndAnother ; "wildcard_and_another")]
    #[test_case(Names::Another ; "another_host")]
    #[test_case(Names::WildcardAndAddress ; "wildcard_and_an_address")]
    #[test_case(Names::BareHost ; "bare_host")]
    #[test_case(Names::WildcardAndBareHost ; "wildcard_and_bare_host")]
    fn a_certificate_for_anything_but_the_wildcard_is_never_installed(names: Names) {
        let fixture = Fixture::new();
        let relay = FakeRelay::new(&[Answer::IssueNaming(names)]);

        let error = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap_err();

        assert!(matches!(error, ConnectFailure::Mismatch(reason) if reason == OTHER_NAME));
        assert_eq!(fixture.certificates.valid_until(), None);
        assert!(fixture.store.certificate().unwrap().is_none());
        assert!(fixture.store.order().unwrap().is_none());
    }

    #[test]
    fn a_refused_order_is_dropped_and_reported() {
        let fixture = Fixture::new();

        let error =
            block_on(fixture.advance(&FakeRelay::new(&[Answer::Refuse]), NOT_BEFORE)).unwrap_err();

        assert!(matches!(error, ConnectFailure::Refused(reason) if reason == ORDER_REFUSED));
        assert!(fixture.store.order().unwrap().is_none());
    }

    /// A device registered before labels kept a certificate for its bare
    /// host, which no client reaches, so it orders the wildcard at once.
    #[test]
    fn a_kept_certificate_for_the_bare_host_is_replaced_by_a_new_wildcard_order() {
        let mut fixture = Fixture::new();
        let authority = CertificateAuthority::new();
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![HOST.to_owned()]).unwrap();
        params.distinguished_name = DistinguishedName::new();
        let csr = params.serialize_request(&key).unwrap();
        let chain_pem = authority.sign(&URL_SAFE_NO_PAD.encode(csr.der()), None);
        let bare = StoredCertificate {
            key_pem: key.serialize_pem(),
            chain_pem,
            cert_id: Some(FIRST_ID.to_owned()),
            not_before: NOT_BEFORE,
            not_after: NOT_AFTER,
            renewal: None,
        };
        fixture.store.save_certificate(Some(&bare)).unwrap();
        assert!(!names_only_the_wildcard(&bare, HOST));
        fixture.restart();
        let relay = FakeRelay::new(&[Answer::Issue]);

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        let orders = relay.orders();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].replaces, None);
        let kept = fixture.store.certificate().unwrap().unwrap();
        assert!(names_only_the_wildcard(&kept, HOST));
        assert_eq!(fixture.certificates.valid_until(), Some(NOT_AFTER));
    }

    /// An order kept from before labels names the bare host, which the
    /// relay refuses whether it was sent or not, so a new wildcard order
    /// replaces it at once.
    #[test_case(false ; "unsubmitted")]
    #[test_case(true ; "submitted")]
    fn an_order_kept_for_the_bare_host_is_replaced_by_a_new_wildcard_order(submitted: bool) {
        let mut fixture = Fixture::new();
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![HOST.to_owned()]).unwrap();
        params.distinguished_name = DistinguishedName::new();
        let bare_csr = URL_SAFE_NO_PAD.encode(params.serialize_request(&key).unwrap().der());
        fixture
            .store
            .save_order(Some(&PendingOrder {
                key_pem: key.serialize_pem(),
                csr: bare_csr.clone(),
                replaces: None,
                submitted,
            }))
            .unwrap();
        fixture.restart();
        let relay = FakeRelay::new(&[Answer::Issue]);

        let next = block_on(fixture.advance(&relay, NOT_BEFORE)).unwrap();

        assert_eq!(next, Next::At(WINDOW_START));
        let orders = relay.orders();
        assert_eq!(orders.len(), 1);
        assert_ne!(orders[0].csr, bare_csr);
        let kept = fixture.store.certificate().unwrap().unwrap();
        assert!(names_only_the_wildcard(&kept, HOST));
    }

    #[test]
    fn the_self_signed_certificate_is_kept_for_its_host() {
        let fixture = Fixture::new();

        let made = self_signed(&fixture.store, HOST).unwrap();

        assert_eq!(self_signed(&fixture.store, HOST).unwrap(), made);
        assert_ne!(
            self_signed(&fixture.store, "other.d.caudra.net").unwrap(),
            made
        );
    }
}
