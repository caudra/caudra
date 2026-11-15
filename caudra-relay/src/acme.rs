//! Orders certificates from an ACME CA through the relay's one account, answering DNS-01
//! challenges through a [`DnsProvider`].

use std::{
    borrow::Cow,
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Write},
    path::Path,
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
use rcgen::KeyPair;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::issuer::{DnsProvider, IssueError, Issuer, TxtRecord};

pub const LETS_ENCRYPT_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
const CHALLENGE_PREFIX: &str = "_acme-challenge";
const MAILTO: &str = "mailto:";
/// Cloudflare serves a new record within seconds; the CA may look before it is everywhere.
const DNS_PROPAGATION: Duration = Duration::from_secs(10);
const ORDER_POLLING: RetryPolicy = RetryPolicy::new().timeout(Duration::from_secs(180));
#[cfg(unix)]
const KEY_FILE_MODE: u32 = 0o600;

pub struct AcmeIssuer {
    account: Account,
    dns: Arc<dyn DnsProvider>,
}

impl AcmeIssuer {
    /// Loads the account key from `key_file`, creating and saving one if the file is missing,
    /// and finds or creates its account on `directory`.
    pub async fn open(
        directory: &str,
        key_file: &Path,
        contact: Option<&str>,
        dns: Arc<dyn DnsProvider>,
        http: reqwest::Client,
    ) -> Result<Self, IssueError> {
        let pkcs8 = PrivatePkcs8KeyDer::from(account_key(key_file)?);
        let key = Key::from_pkcs8_der(pkcs8.clone_key())?;
        let (account, _) = Account::builder_with_http(Box::new(AcmeHttp(http)))
            .create_from_key((key, PrivateKeyDer::Pkcs8(pkcs8)), directory.to_owned())
            .await?;
        if let Some(contact) = contact {
            let contact = match contact.starts_with(MAILTO) {
                true => Cow::Borrowed(contact),
                false => Cow::Owned(format!("{MAILTO}{contact}")),
            };
            account.update_contacts(&[contact.as_ref()]).await?;
        }
        info!(directory, account = account.id(), "ACME account ready");
        Ok(Self { account, dns })
    }

    async fn authorize(
        &self,
        order: &mut instant_acme::Order,
        records: &mut Vec<TxtRecord>,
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
            let mut challenge = authorization
                .challenge(ChallengeType::Dns01)
                .ok_or_else(|| IssueError::Refused("no DNS-01 challenge offered".into()))?;
            let name = format!("{CHALLENGE_PREFIX}.{}", challenge.identifier());
            let value = challenge.key_authorization().dns_value();
            records.push(self.dns.set_txt(&name, &value).await?);
            sleep(DNS_PROPAGATION).await;
            challenge.set_ready().await?;
        }
        match order.poll_ready(&ORDER_POLLING).await? {
            OrderStatus::Ready => Ok(()),
            status => Err(IssueError::Refused(format!("order is {status:?}"))),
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
        let identifiers = [Identifier::Dns(domain.to_owned())];
        let mut new_order = NewOrder::new(&identifiers);
        if let Some(replaces) = replaces {
            new_order = new_order.replaces(certificate_identifier(replaces)?);
        }
        let mut order = self.account.new_order(&new_order).await?;
        let mut records = Vec::new();
        let authorized = self.authorize(&mut order, &mut records).await;
        for record in &records {
            if let Err(error) = self.dns.remove_txt(record).await {
                warn!(name = record.name, %error, "removing a challenge record failed");
            }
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

    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
        let certificate = CertificateDer::from(leaf_der);
        self.account
            .revoke(&RevocationRequest {
                certificate: &certificate,
                reason: None,
            })
            .await?;
        Ok(())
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
            let key = KeyPair::generate()?;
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
    use tempfile::TempDir;

    use super::*;

    const KEY_FILE: &str = "acme-account.pem";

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
