//! Orders certificates from an ACME CA through one account, answering DNS-01 challenges
//! through a [`DnsProvider`] or TLS-ALPN-01 challenges on the relay's own listener.

use std::{
    borrow::Cow,
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use caudra_connect::api::RenewalWindow;
use http::{Request, Response};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, CertificateIdentifier, ChallengeType,
    Error as AcmeError, HttpClient, Identifier, Key, NewOrder, OrderStatus, RetryPolicy,
    RevocationRequest,
};
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::{
    issuer::{DeferredIssuer, DnsProvider, IssueError, Issuer, Revoker, TxtRecord},
    registry::{ChallengeIntent, Registry},
    tls::AlpnChallenges,
    unix_now,
};

pub const LETS_ENCRYPT_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
const CHALLENGE_PREFIX: &str = "_acme-challenge";
const MAILTO: &str = "mailto:";
const NO_DNS_01: &str = "no DNS-01 challenge offered";
const NO_TLS_ALPN_01: &str = "no TLS-ALPN-01 challenge offered";
const ORDER_POLLING: RetryPolicy = RetryPolicy::new().timeout(Duration::from_secs(180));
const OPEN_RETRY_FIRST: Duration = Duration::from_secs(5);
const OPEN_RETRY_LAST: Duration = Duration::from_secs(5 * 60);
const ALREADY_REVOKED: &str = "urn:ietf:params:acme:error:alreadyRevoked";
#[cfg(unix)]
const KEY_FILE_MODE: u32 = 0o600;

/// The DNS-01 records orders create, kept in the registry from before they exist so an order
/// cut short leaves none behind past the next start.
pub struct Challenges {
    dns: Arc<dyn DnsProvider>,
    registry: Registry,
}

impl Challenges {
    pub fn new(dns: Arc<dyn DnsProvider>, registry: Registry) -> Self {
        Self { dns, registry }
    }

    /// Records the intent to create the record, creates it, then records its id. A record
    /// whose id cannot be recorded is removed again at once.
    async fn set(&self, name: &str, value: &str) -> Result<TxtRecord, IssueError> {
        let intent = self
            .registry
            .add_challenge_intent(name.to_owned(), value.to_owned(), unix_now())
            .await?;
        let record = self.dns.set_txt(name, value).await?;
        let recorded = self
            .registry
            .record_challenge(intent, record.clone(), unix_now())
            .await;
        if let Err(error) = recorded {
            match self.dns.remove_txt(&record).await {
                Ok(()) => {
                    if let Err(error) = self.registry.remove_challenge_intent(intent).await {
                        warn!(name, %error, "forgetting a removed challenge record failed");
                    }
                }
                Err(error) => warn!(name, %error, "removing an unrecorded challenge record failed"),
            }
            return Err(error.into());
        }
        Ok(record)
    }

    async fn remove_intended(&self, intent: &ChallengeIntent) -> Result<(), IssueError> {
        for record in self.dns.find_txt(&intent.name, &intent.value).await? {
            self.dns.remove_txt(&record).await?;
        }
        self.registry.remove_challenge_intent(intent.id).await?;
        Ok(())
    }

    async fn remove(&self, record: &TxtRecord) -> Result<(), IssueError> {
        self.dns.remove_txt(record).await?;
        self.registry
            .remove_challenge_record(record.id.clone())
            .await?;
        Ok(())
    }

    /// Removes the records an earlier run created and never removed, including those it
    /// stopped before recording, which are found by name and value, then what the provider
    /// kept beside them.
    pub async fn reconcile(&self) {
        let intents = match self.registry.challenge_intents().await {
            Ok(intents) => intents,
            Err(error) => {
                warn!(%error, "reading interrupted challenge records failed");
                Vec::new()
            }
        };
        for intent in intents {
            match self.remove_intended(&intent).await {
                Ok(()) => info!(
                    name = intent.name,
                    "removed an interrupted challenge record"
                ),
                Err(error) => {
                    warn!(name = intent.name, %error, "removing an interrupted challenge record failed");
                }
            }
        }
        let records = match self.registry.challenge_records().await {
            Ok(records) => records,
            Err(error) => {
                warn!(%error, "reading leftover challenge records failed");
                Vec::new()
            }
        };
        for record in records {
            match self.remove(&record).await {
                Ok(()) => info!(name = record.name, "removed a leftover challenge record"),
                Err(error) => {
                    warn!(name = record.name, %error, "removing a leftover challenge record failed");
                }
            }
        }
        if let Err(error) = self.dns.remove_strays().await {
            warn!(%error, "removing DNS records no challenge needs any more failed");
        }
    }
}

/// Where the relay's ACME account lives.
pub struct AcmeAccount {
    pub directory: String,
    /// The account key, PEM. Created on first start when missing.
    pub key_file: PathBuf,
    pub contact: Option<String>,
}

impl AcmeAccount {
    /// Creates the account key when the file is missing, before issuers that share it open the
    /// account at once.
    pub fn ensure_key(&self) -> Result<(), IssueError> {
        account_key(&self.key_file).map(drop)
    }
}

/// How an account proves control of the names it orders.
pub enum Solver {
    /// DNS-01 records through a DNS provider, for device names.
    Dns(Challenges),
    /// TLS-ALPN-01 certificates the relay presents on its own listener, for its own hosts.
    TlsAlpn(Arc<AlpnChallenges>),
}

/// A challenge an order put in place, removed again once the order ends.
enum Placed {
    Txt(TxtRecord),
    Alpn(String),
}

pub struct AcmeIssuer {
    account: Account,
    solver: Solver,
}

impl AcmeIssuer {
    /// Removes leftover challenge records, then opens the account on a background task,
    /// retrying with backoff until the CA answers. The issuer fails fast until then.
    pub fn spawn(
        account: AcmeAccount,
        solver: Solver,
        http: reqwest::Client,
    ) -> Arc<DeferredIssuer> {
        let deferred = Arc::new(DeferredIssuer::default());
        let opened = Arc::clone(&deferred);
        tokio::spawn(async move {
            if let Solver::Dns(challenges) = &solver {
                challenges.reconcile().await;
            }
            let mut retry = OPEN_RETRY_FIRST;
            loop {
                match Self::open_account(&account, http.clone()).await {
                    Ok(acme) => {
                        if let Solver::Dns(challenges) = &solver {
                            let dns = Arc::clone(&challenges.dns);
                            let account_url = acme.id().to_owned();
                            tokio::spawn(async move { dns.check_caa(&account_url).await });
                        }
                        opened.set(Arc::new(Self {
                            account: acme,
                            solver,
                        }));
                        return;
                    }
                    Err(error) => {
                        warn!(
                            directory = account.directory,
                            %error,
                            retry_secs = retry.as_secs(),
                            "opening the ACME account failed"
                        );
                        sleep(retry).await;
                        retry = (retry * 2).min(OPEN_RETRY_LAST);
                    }
                }
            }
        });
        deferred
    }

    /// Loads the account key, creating and saving one if the file is missing, and finds or
    /// creates its account on the directory.
    async fn open_account(
        account: &AcmeAccount,
        http: reqwest::Client,
    ) -> Result<Account, IssueError> {
        let pkcs8 = PrivatePkcs8KeyDer::from(account_key(&account.key_file)?);
        let key = Key::from_pkcs8_der(pkcs8.clone_key())?;
        let (opened, _) = Account::builder_with_http(Box::new(AcmeHttp(http)))
            .create_from_key(
                (key, PrivateKeyDer::Pkcs8(pkcs8)),
                account.directory.clone(),
            )
            .await?;
        if let Some(contact) = &account.contact {
            let contact = match contact.starts_with(MAILTO) {
                true => Cow::Borrowed(contact.as_str()),
                false => Cow::Owned(format!("{MAILTO}{contact}")),
            };
            opened.update_contacts(&[contact.as_ref()]).await?;
        }
        info!(
            directory = account.directory,
            account = opened.id(),
            "ACME account ready"
        );
        Ok(opened)
    }

    async fn authorize(
        &self,
        order: &mut instant_acme::Order,
        placed: &mut Vec<Placed>,
    ) -> Result<(), IssueError> {
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization?;
            match authorization.status {
                AuthorizationStatus::Valid => continue,
                AuthorizationStatus::Pending => {}
                status => {
                    return Err(IssueError::Refused(format!("authorization is {status:?}")));
                }
            }
            match &self.solver {
                Solver::Dns(challenges) => {
                    let mut challenge = authorization
                        .challenge(ChallengeType::Dns01)
                        .ok_or_else(|| IssueError::Refused(NO_DNS_01.into()))?;
                    let Identifier::Dns(domain) = challenge.identifier().identifier else {
                        return Err(IssueError::Refused(NO_DNS_01.into()));
                    };
                    let name = format!("{CHALLENGE_PREFIX}.{domain}");
                    let value = challenge.key_authorization().dns_value();
                    placed.push(Placed::Txt(challenges.set(&name, &value).await?));
                    if let Err(error) = challenges.dns.wait_visible(&name, &value).await {
                        warn!(name, %error, "asking the CA to validate anyway");
                    }
                    challenge.set_ready().await?;
                }
                Solver::TlsAlpn(challenges) => {
                    let mut challenge = authorization
                        .challenge(ChallengeType::TlsAlpn01)
                        .ok_or_else(|| IssueError::Refused(NO_TLS_ALPN_01.into()))?;
                    let host = challenge.identifier().to_string();
                    let digest = challenge.key_authorization().digest();
                    let digest = digest
                        .as_ref()
                        .try_into()
                        .map_err(|_| IssueError::Refused(NO_TLS_ALPN_01.into()))?;
                    challenges.insert(&host, digest)?;
                    placed.push(Placed::Alpn(host));
                    challenge.set_ready().await?;
                }
            }
        }
        match order.poll_ready(&ORDER_POLLING).await? {
            OrderStatus::Ready => Ok(()),
            status => Err(IssueError::Refused(format!("order is {status:?}"))),
        }
    }

    async fn remove(&self, placed: Placed) {
        match (&self.solver, placed) {
            (Solver::Dns(challenges), Placed::Txt(record)) => {
                if let Err(error) = challenges.remove(&record).await {
                    warn!(name = record.name, %error, "removing a challenge record failed");
                }
            }
            (Solver::TlsAlpn(challenges), Placed::Alpn(host)) => challenges.remove(&host),
            _ => {}
        }
    }
}

#[async_trait]
impl Issuer for AcmeIssuer {
    async fn order(
        &self,
        domain: &str,
        csr_der: &[u8],
        replaces: Option<&str>,
    ) -> Result<String, IssueError> {
        let not_ordered = |error: IssueError| IssueError::NotOrdered(Box::new(error));
        let identifiers = [Identifier::Dns(domain.to_owned())];
        let mut new_order = NewOrder::new(&identifiers);
        if let Some(replaces) = replaces {
            new_order = new_order.replaces(certificate_identifier(replaces).map_err(not_ordered)?);
        }
        let mut order = match self.account.new_order(&new_order).await {
            Ok(order) => order,
            Err(error) if no_order_created(&error) => return Err(not_ordered(error.into())),
            Err(error) => return Err(error.into()),
        };
        let mut placed = Vec::new();
        let authorized = self.authorize(&mut order, &mut placed).await;
        for placed in placed {
            self.remove(placed).await;
        }
        authorized?;
        order.finalize_csr(csr_der).await?;
        Ok(order.poll_certificate(&ORDER_POLLING).await?)
    }

    async fn renewal_window(&self, cert_id: &str) -> Result<Option<RenewalWindow>, IssueError> {
        let unix = |time: i64| u64::try_from(time).unwrap_or_default();
        match self
            .account
            .renewal_info(&certificate_identifier(cert_id)?)
            .await
        {
            Ok((info, _)) => Ok(Some(RenewalWindow {
                start: unix(info.suggested_window.start.unix_timestamp()),
                end: unix(info.suggested_window.end.unix_timestamp()),
            })),
            Err(AcmeError::Unsupported(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

#[async_trait]
impl Revoker for AcmeIssuer {
    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
        revoke_leaf(&self.account, leaf_der).await
    }
}

/// An existing ACME account that only revokes, for an operator's revocation.
pub struct AcmeRevoker(Account);

impl AcmeRevoker {
    /// Opens the account whose key `account` names. Refuses a missing key file rather than
    /// create an account, which could revoke nothing.
    pub async fn open(account: &AcmeAccount, http: reqwest::Client) -> Result<Self, IssueError> {
        fs::metadata(&account.key_file)?;
        Ok(Self(AcmeIssuer::open_account(account, http).await?))
    }
}

#[async_trait]
impl Revoker for AcmeRevoker {
    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
        revoke_leaf(&self.0, leaf_der).await
    }
}

/// Revokes with no reason given. Let's Encrypt accepts `keyCompromise` only when the
/// certificate's own key signs the request, which the issuer never holds.
async fn revoke_leaf(account: &Account, leaf_der: &[u8]) -> Result<(), IssueError> {
    let certificate = CertificateDer::from(leaf_der);
    let revoked = account
        .revoke(&RevocationRequest {
            certificate: &certificate,
            reason: None,
        })
        .await;
    match revoked {
        Err(AcmeError::Api(problem)) if problem.r#type.as_deref() == Some(ALREADY_REVOKED) => {
            Ok(())
        }
        revoked => Ok(revoked?),
    }
}

/// Whether a failed `newOrder` request certainly left no order at the CA: the CA answered
/// with a problem, or the relay never connected.
fn no_order_created(error: &AcmeError) -> bool {
    match error {
        AcmeError::Api(_) => true,
        AcmeError::Other(error) => error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_connect),
        _ => false,
    }
}

fn certificate_identifier(cert_id: &str) -> Result<CertificateIdentifier<'_>, IssueError> {
    let (authority_key_identifier, serial) = cert_id
        .split_once('.')
        .ok_or_else(|| IssueError::Refused(format!("{cert_id} is not an ARI certificate id")))?;
    Ok(CertificateIdentifier {
        authority_key_identifier: Cow::Borrowed(authority_key_identifier),
        serial: Cow::Borrowed(serial),
    })
}

/// The PKCS#8 DER of the P-256 account key kept in `path` as PEM.
fn account_key(path: &Path) -> Result<Vec<u8>, IssueError> {
    match fs::read_to_string(path) {
        Ok(pem) => Ok(KeyPair::from_pem(&pem)?.serialize_der()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, KEY_FILE_MODE);
            options
                .open(path)?
                .write_all(key.serialize_pem().as_bytes())?;
            info!(path = %path.display(), "created a new ACME account key");
            Ok(key.serialize_der())
        }
        Err(error) => Err(error.into()),
    }
}

/// Sends instant-acme's requests through reqwest, whose TLS names its own crypto provider.
struct AcmeHttp(reqwest::Client);

impl HttpClient for AcmeHttp {
    fn request(
        &self,
        request: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, AcmeError>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move {
            let request = reqwest::Request::try_from(request.map(reqwest::Body::wrap))
                .map_err(|error| AcmeError::Other(Box::new(error)))?;
            let response = client
                .execute(request)
                .await
                .map_err(|error| AcmeError::Other(Box::new(error)))?;
            Ok(BytesResponse::from(Response::<reqwest::Body>::from(
                response,
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{future, sync::Arc};

    use async_trait::async_trait;
    use instant_acme::Key;
    use rusqlite::Connection;
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use super::{Challenges, account_key, certificate_identifier};
    use crate::{
        issuer::{DnsError, DnsProvider, TxtRecord},
        registry::Registry,
        testing::FakeDns,
    };

    const KEY_FILE: &str = "acme-account.pem";
    const DB_FILE: &str = "relay.db";
    const NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const VALUE: &str = "challenge-digest";
    const OTHER_VALUE: &str = "another-order";
    const BREAK_RECORDS: &str = "DROP TABLE challenge_records";

    /// Creates records, then never answers, as a relay stopped right after its provider
    /// created one.
    struct StopsAfterCreating {
        dns: Arc<FakeDns>,
        created: Notify,
    }

    #[async_trait]
    impl DnsProvider for StopsAfterCreating {
        async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError> {
            self.dns.set_txt(name, value).await?;
            self.created.notify_one();
            future::pending().await
        }

        async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError> {
            self.dns.remove_txt(record).await
        }

        async fn find_txt(&self, name: &str, value: &str) -> Result<Vec<TxtRecord>, DnsError> {
            self.dns.find_txt(name, value).await
        }

        async fn wait_visible(&self, name: &str, value: &str) -> Result<(), DnsError> {
            self.dns.wait_visible(name, value).await
        }
    }

    #[tokio::test]
    async fn a_record_created_before_a_stop_is_found_and_removed_at_the_next_start() {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let dns = Arc::new(FakeDns::default());
        let unrelated = dns.set_txt(NAME, OTHER_VALUE).await.unwrap();
        let stopping = Arc::new(StopsAfterCreating {
            dns: dns.clone(),
            created: Notify::new(),
        });
        let challenges = Challenges::new(stopping.clone(), registry.clone());
        tokio::select! {
            set = challenges.set(NAME, VALUE) => panic!("expected the provider to stop, got {set:?}"),
            () = stopping.created.notified() => {}
        }
        drop(challenges);
        assert_eq!(dns.records().len(), 2);

        Challenges::new(dns.clone(), registry.clone())
            .reconcile()
            .await;

        assert_eq!(dns.records(), vec![unrelated]);
        assert!(registry.challenge_intents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_record_whose_id_cannot_be_recorded_is_removed_at_once() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DB_FILE);
        let registry = Registry::open(&path).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch(BREAK_RECORDS)
            .unwrap();
        let dns = Arc::new(FakeDns::default());

        let set = Challenges::new(dns.clone(), registry.clone())
            .set(NAME, VALUE)
            .await;

        assert!(set.is_err());
        assert_eq!(dns.created(), 1);
        assert!(dns.records().is_empty());
        assert!(registry.challenge_intents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn records_an_interrupted_order_left_are_removed_at_the_next_start() {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let dns = Arc::new(FakeDns::default());
        let challenges = Challenges::new(dns.clone(), registry.clone());
        let removed = challenges.set(NAME, VALUE).await.unwrap();
        challenges.remove(&removed).await.unwrap();
        let left = challenges.set(NAME, VALUE).await.unwrap();
        drop(challenges);
        assert_eq!(dns.records(), vec![left]);

        Challenges::new(dns.clone(), registry.clone())
            .reconcile()
            .await;

        assert!(dns.records().is_empty());
        assert!(registry.challenge_records().await.unwrap().is_empty());
    }

    #[test]
    fn account_key_is_created_once_and_reloaded() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(KEY_FILE);
        let created = account_key(&path).unwrap();
        assert_eq!(account_key(&path).unwrap(), created);
        Key::from_pkcs8_der(PrivatePkcs8KeyDer::from(created)).unwrap();
    }

    #[test]
    fn certificate_identifier_splits_at_the_dot() {
        let id = certificate_identifier("aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE").unwrap();
        assert_eq!(id.to_string(), "aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE");
        assert!(certificate_identifier("no-dot").is_err());
    }
}
