//! Who signs certificates and who answers DNS-01 challenges, behind traits so tests and other
//! CAs can stand in for Let's Encrypt and Cloudflare.

use async_trait::async_trait;
use caudra_connect::api::RenewalWindow;
use thiserror::Error;

use crate::certificates::CertificateError;

#[derive(Debug, Error)]
pub enum IssueError {
    #[error("ACME failed: {0}")]
    Acme(#[from] instant_acme::Error),
    #[error(transparent)]
    Dns(#[from] DnsError),
    #[error("certificate request could not be built: {0}")]
    Request(#[from] rcgen::Error),
    #[error(transparent)]
    Certificate(#[from] CertificateError),
    #[error("ACME account key file failed: {0}")]
    AccountKey(#[from] std::io::Error),
    #[error("certificate authority refused the order: {0}")]
    Refused(String),
}

#[derive(Debug, Error)]
pub enum DnsError {
    #[error("DNS API request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("DNS API refused the change: {0}")]
    Api(String),
    #[error("{0} is not a challenge record this relay may change")]
    OutsideZone(String),
}

#[async_trait]
pub trait Issuer: Send + Sync + 'static {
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

    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError>;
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
}
