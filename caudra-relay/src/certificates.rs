//! Checks device CSRs and reads what the relay needs from issued certificates.

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use caudra_connect::api::RenewalWindow;
#[cfg(debug_assertions)]
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use ring::digest::{SHA256, digest};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use thiserror::Error;
use tracing::warn;
use x509_parser::{
    certification_request::X509CertificationRequest, extensions::GeneralName,
    extensions::ParsedExtension, parse_x509_certificate, prelude::FromDer,
};

use crate::issuer::{IssueError, Issuer};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CsrError {
    #[error("CSR is not base64url DER")]
    Encoding,
    #[error("CSR does not parse")]
    Malformed,
    #[error("CSR signature does not verify")]
    Signature,
    #[error("CSR must name {0} as its only subject alternative name and common name")]
    Names(String),
}

#[derive(Debug, Error)]
pub enum CertificateError {
    #[error("issued chain holds no PEM certificate")]
    Missing,
    #[error("issued certificate does not parse")]
    Malformed,
    #[error("issued certificate has no authority key identifier")]
    NoAuthorityKeyId,
}

/// An issued certificate as the registry keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub chain_pem: String,
    /// The ARI certificate id: base64url(AKI keyIdentifier) "." base64url(serial).
    pub cert_id: String,
    pub not_after: u64,
    pub renewal: RenewalWindow,
}

/// The leaf of an issued chain.
pub struct Leaf {
    pub der: Vec<u8>,
    pub cert_id: String,
    pub not_before: u64,
    pub not_after: u64,
}

pub fn decode_csr(csr: &str) -> Result<Vec<u8>, CsrError> {
    BASE64_URL_SAFE_NO_PAD
        .decode(csr)
        .map_err(|_| CsrError::Encoding)
}

/// Checks the CSR's signature and that `host` is its only name. Returns the hash that
/// identifies its public key.
pub fn check_csr(der: &[u8], host: &str) -> Result<String, CsrError> {
    let (rest, csr) = X509CertificationRequest::from_der(der).map_err(|_| CsrError::Malformed)?;
    if !rest.is_empty() {
        return Err(CsrError::Malformed);
    }
    csr.verify_signature().map_err(|_| CsrError::Signature)?;
    let names: Vec<&GeneralName<'_>> = csr
        .requested_extensions()
        .into_iter()
        .flatten()
        .filter_map(|extension| match extension {
            ParsedExtension::SubjectAlternativeName(names) => Some(&names.general_names),
            _ => None,
        })
        .flatten()
        .collect();
    let info = &csr.certification_request_info;
    let only_host = matches!(names.as_slice(), [GeneralName::DNSName(name)] if *name == host);
    let common_names_match = info
        .subject
        .iter_common_name()
        .all(|name| name.as_str() == Ok(host));
    if !only_host || !common_names_match {
        return Err(CsrError::Names(host.to_owned()));
    }
    Ok(key_hash(info.subject_pki.raw))
}

pub fn key_hash(spki: &[u8]) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, spki))
}

pub fn leaf(chain_pem: &str) -> Result<Leaf, CertificateError> {
    let der = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .next()
        .ok_or(CertificateError::Missing)?
        .map_err(|_| CertificateError::Malformed)?;
    parse_leaf(&der)
}

pub fn parse_leaf(der: &[u8]) -> Result<Leaf, CertificateError> {
    let (_, certificate) = parse_x509_certificate(der).map_err(|_| CertificateError::Malformed)?;
    let authority_key_id = certificate
        .extensions()
        .iter()
        .find_map(|extension| match extension.parsed_extension() {
            ParsedExtension::AuthorityKeyIdentifier(identifier) => {
                identifier.key_identifier.as_ref().map(|id| id.0)
            }
            _ => None,
        })
        .ok_or(CertificateError::NoAuthorityKeyId)?;
    let cert_id = format!(
        "{}.{}",
        BASE64_URL_SAFE_NO_PAD.encode(authority_key_id),
        BASE64_URL_SAFE_NO_PAD.encode(certificate.tbs_certificate.raw_serial())
    );
    let validity = certificate.validity();
    let unix = |time: i64| u64::try_from(time).unwrap_or_default();
    Ok(Leaf {
        cert_id,
        not_before: unix(validity.not_before.timestamp()),
        not_after: unix(validity.not_after.timestamp()),
        der: der.to_vec(),
    })
}

/// The window to renew in when the CA offers no ARI: the middle third of the validity.
pub fn middle_third(not_before: u64, not_after: u64) -> RenewalWindow {
    let third = not_after.saturating_sub(not_before) / 3;
    RenewalWindow {
        start: not_before + third,
        end: not_before + 2 * third,
    }
}

/// Orders through `issuer` and reads the result, with the CA's ARI window or the middle third.
pub async fn issue(
    issuer: &dyn Issuer,
    domain: &str,
    csr_der: &[u8],
    replaces: Option<&str>,
) -> Result<Issued, IssueError> {
    let chain_pem = issuer.order(domain, csr_der, replaces).await?;
    let leaf = leaf(&chain_pem)?;
    let renewal = match issuer.renewal_window(&leaf.cert_id).await {
        Ok(Some(window)) => window,
        Ok(None) => middle_third(leaf.not_before, leaf.not_after),
        Err(error) => {
            warn!(%error, domain, "no ARI renewal window, renewing in the middle third");
            middle_third(leaf.not_before, leaf.not_after)
        }
    };
    Ok(Issued {
        chain_pem,
        cert_id: leaf.cert_id,
        not_after: leaf.not_after,
        renewal,
    })
}

/// A fresh key and a CSR naming only `host`: the PKCS#8 key, then the CSR's DER.
#[cfg(debug_assertions)]
pub fn key_and_csr(host: &str) -> Result<(Vec<u8>, Vec<u8>), rcgen::Error> {
    let key = KeyPair::generate()?;
    let mut params = CertificateParams::new(vec![host.to_owned()])?;
    params.distinguished_name = DistinguishedName::new();
    let csr = params.serialize_request(&key)?;
    Ok((key.serialize_der(), csr.der().to_vec()))
}

#[cfg(test)]
mod tests {
    use caudra_connect::api::RenewalWindow;
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PublicKeyData, SanType};
    use test_case::test_case;

    use super::{CsrError, check_csr, key_hash, middle_third};

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const OTHER: &str = "bold-heron-2zzz.d.caudra.net";

    fn csr(names: &[&str], common_name: Option<&str>) -> (KeyPair, Vec<u8>) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        if let Some(common_name) = common_name {
            params
                .distinguished_name
                .push(DnType::CommonName, common_name);
        }
        params.subject_alt_names = names
            .iter()
            .map(|name| SanType::DnsName((*name).try_into().unwrap()))
            .collect();
        let der = params.serialize_request(&key).unwrap().der().to_vec();
        (key, der)
    }

    #[test]
    fn accepts_the_device_host_and_hashes_its_key() {
        let (key, der) = csr(&[HOST], Some(HOST));
        assert_eq!(
            check_csr(&der, HOST),
            Ok(key_hash(&key.subject_public_key_info()))
        );
    }

    #[test_case(&[OTHER], None ; "other_host")]
    #[test_case(&[HOST, OTHER], None ; "extra_name")]
    #[test_case(&[], Some(HOST) ; "no_names")]
    #[test_case(&[HOST], Some(OTHER) ; "other_common_name")]
    fn refuses_other_names(names: &[&str], common_name: Option<&str>) {
        let (_, der) = csr(names, common_name);
        assert_eq!(check_csr(&der, HOST), Err(CsrError::Names(HOST.into())));
    }

    #[test]
    fn refuses_a_tampered_signature() {
        let (_, mut der) = csr(&[HOST], None);
        let last = der.len() - 1;
        der[last] ^= 1;
        assert_eq!(check_csr(&der, HOST), Err(CsrError::Signature));
    }

    #[test_case(b"" ; "empty")]
    #[test_case(b"\x30\x03\x02\x01\x00" ; "not_a_csr")]
    fn refuses_garbage(der: &[u8]) {
        assert_eq!(check_csr(der, HOST), Err(CsrError::Malformed));
    }

    #[test]
    fn middle_third_splits_validity() {
        assert_eq!(
            middle_third(900, 1_800),
            RenewalWindow {
                start: 1_200,
                end: 1_500
            }
        );
    }
}
