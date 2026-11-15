//! Request and response bodies of the relay's signed HTTP API.

use serde::{Deserialize, Serialize};

use crate::key::PublicKey;

pub const DEFAULT_RELAY_URL: &str = "https://relay.caudra.net";
pub const DEFAULT_DEVICE_ZONE: &str = "d.caudra.net";
pub const PATH_DEVICES: &str = "/v1/devices";
pub const PATH_TUNNEL: &str = "/v1/tunnel";
pub const PATH_HEALTH: &str = "/healthz";

pub fn device_path(id: &str) -> String {
    format!("{PATH_DEVICES}/{id}")
}

pub fn certificate_path(id: &str) -> String {
    format!("{PATH_DEVICES}/{id}/certificate")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub public_key: PublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateOrder {
    /// The CSR's DER, base64url without padding.
    pub csr: String,
    /// The certificate this order renews, so the CA counts it as an ARI renewal.
    pub replaces: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificateState {
    Pending,
    Issued,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateStatus {
    pub state: CertificateState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal: Option<RenewalWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The ARI suggested renewal window, in unix seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewalWindow {
    pub start: u64,
    pub end: u64,
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(
        CertificateStatus { state: CertificateState::Pending, chain_pem: None, cert_id: None, renewal: None, error: None },
        r#"{"state":"pending"}"#
        ; "pending"
    )]
    #[test_case(
        CertificateStatus {
            state: CertificateState::Issued,
            chain_pem: Some("PEM".into()),
            cert_id: Some("aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE".into()),
            renewal: Some(RenewalWindow { start: 1_700_000_000, end: 1_700_086_400 }),
            error: None,
        },
        r#"{"state":"issued","chain_pem":"PEM","cert_id":"aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE","renewal":{"start":1700000000,"end":1700086400}}"#
        ; "issued"
    )]
    fn certificate_status_matches_golden_json(status: CertificateStatus, json: &str) {
        assert_eq!(serde_json::to_string(&status).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<CertificateStatus>(json).unwrap(),
            status
        );
    }

    #[test]
    fn paths_name_the_device() {
        assert_eq!(device_path("abc"), "/v1/devices/abc");
        assert_eq!(certificate_path("abc"), "/v1/devices/abc/certificate");
    }
}
