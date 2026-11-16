//! Who signs certificates and who answers DNS-01 challenges, behind traits so tests and other
//! CAs can stand in for Let's Encrypt and Cloudflare.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use caudra_connect::api::RenewalWindow;
use thiserror::Error;

use crate::{certificates::CertificateError, registry::RegistryError};

#[derive(Debug, Error)]
pub enum IssueError {
    #[error("ACME failed: {0}")]
    Acme(#[from] instant_acme::Error),
    #[error(transparent)]
    Dns(#[from] DnsError),
    #[error("certificate request could not be built: {0}")]
    Request(#[from] rcgen::Error),
    #[error("challenge certificate does not load: {0}")]
    Tls(#[from] rustls::Error),
    #[error(transparent)]
    Certificate(#[from] CertificateError),
    #[error("ACME account key file failed: {0}")]
    AccountKey(#[from] std::io::Error),
    #[error("certificate authority refused the order: {0}")]
    Refused(String),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error("the certificate authority is not reachable yet")]
    Unavailable,
    /// Failed before the CA created an order, so the order counts against no limit.
    #[error("{0}")]
    NotOrdered(Box<IssueError>),
}

impl IssueError {
    /// Whether the order may have reached the CA and counts against its limits.
    pub fn reached_ca(&self) -> bool {
        !matches!(self, Self::Unavailable | Self::NotOrdered(_))
    }
}

#[derive(Debug, Error)]
pub enum DnsError {
    #[error("DNS API request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("DNS API refused the change: {0}")]
    Api(String),
    #[error("{0} is not a challenge record this relay may change")]
    OutsideZone(String),
    #[error("record {id} is not the challenge record {name}, so it was left alone")]
    NotChallenge { id: String, name: String },
    #[error("{name} is not in the DNS zone {zone}")]
    OutsideDomain { name: String, zone: String },
    #[error("public resolvers did not answer {0} with the challenge in time")]
    NotVisible(String),
}

#[async_trait]
pub trait Revoker: Send + Sync + 'static {
    /// Revokes the certificate whose leaf is `leaf_der` with the CA. A certificate the CA
    /// revoked already counts as revoked.
    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError>;
}

#[async_trait]
pub trait Issuer: Revoker {
    /// False while orders would fail without reaching the CA.
    fn ready(&self) -> bool {
        true
    }

    /// Orders a certificate for `domain` from a CSR in DER and returns the PEM chain, leaf first.
    /// `replaces` is the ARI id of the certificate this order renews.
    async fn order(
        &self,
        domain: &str,
        csr_der: &[u8],
        replaces: Option<&str>,
    ) -> Result<String, IssueError>;

    /// The CA's suggested renewal window for an ARI certificate id, or `None` without ARI.
    async fn renewal_window(&self, cert_id: &str) -> Result<Option<RenewalWindow>, IssueError>;
}

/// A TXT record a [`DnsProvider`] created, so it can remove that exact record again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxtRecord {
    pub name: String,
    pub id: String,
}

#[async_trait]
pub trait DnsProvider: Send + Sync + 'static {
    async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError>;

    async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError>;

    /// The TXT records named `name` that hold `value`.
    async fn find_txt(&self, name: &str, value: &str) -> Result<Vec<TxtRecord>, DnsError>;

    /// Resolves once public resolvers answer `name` with `value`, or fails with
    /// [`DnsError::NotVisible`] at the provider's deadline.
    async fn wait_visible(&self, name: &str, value: &str) -> Result<(), DnsError>;

    /// Removes what the provider keeps beside challenge records once none needs it, such as
    /// what an interrupted run left. A provider that keeps nothing beside them has none.
    async fn remove_strays(&self) -> Result<(), DnsError> {
        Ok(())
    }

    /// Warns unless the device zone's CAA records bind issuance to the ACME account at
    /// `account_url` and to DNS-01. Never fails. A provider without public DNS checks nothing.
    async fn check_caa(&self, _account_url: &str) {}
}

/// The issuer the relay starts with while its real one, such as an ACME account whose CA is
/// not reachable yet, is still opening. Calls fail with [`IssueError::Unavailable`] until
/// [`DeferredIssuer::set`].
#[derive(Default)]
pub struct DeferredIssuer(OnceLock<Arc<dyn Issuer>>);

impl DeferredIssuer {
    pub fn set(&self, issuer: Arc<dyn Issuer>) {
        let _ = self.0.set(issuer);
    }

    fn issuer(&self) -> Result<&dyn Issuer, IssueError> {
        self.0.get().map(Arc::as_ref).ok_or(IssueError::Unavailable)
    }
}

#[async_trait]
impl Issuer for DeferredIssuer {
    fn ready(&self) -> bool {
        self.0.get().is_some_and(|issuer| issuer.ready())
    }

    async fn order(
        &self,
        domain: &str,
        csr_der: &[u8],
        replaces: Option<&str>,
    ) -> Result<String, IssueError> {
        self.issuer()?.order(domain, csr_der, replaces).await
    }

    async fn renewal_window(&self, cert_id: &str) -> Result<Option<RenewalWindow>, IssueError> {
        self.issuer()?.renewal_window(cert_id).await
    }
}

#[async_trait]
impl Revoker for DeferredIssuer {
    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
        self.issuer()?.revoke(leaf_der).await
    }
}
