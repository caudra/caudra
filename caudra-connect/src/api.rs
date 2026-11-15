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

/// A state this build does not know decodes as [`CertificateState::Unknown`], which a device
/// answers by keeping what it has and asking again later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificateState {
    Pending,
    Issued,
    Failed,
    /// The issued certificate was revoked; order a new one with a fresh key.
    Revoked,
    #[serde(other)]
    Unknown,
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

/// Why the relay refused a request, so a device can tell an order in flight from one it must
/// send again. A code this build does not know decodes as [`ErrorCode::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The request's signature, timestamp or nonce did not check out.
    Unauthorized,
    /// The client address or device sent too many requests; try again later.
    RateLimited,
    /// The relay is at capacity; try again later.
    Busy,
    UnknownDevice,
    Revoked,
    InvalidRequest,
    InvalidCsr,
    NoCertificate,
    RegistrationQuota,
    OrderQuota,
    /// The relay ordered as many new certificates this week as its CA allows.
    IssuanceBudget,
    /// Another order for this device is in flight; poll it.
    OrderPending,
    /// The CSR's key was used before; order again with a fresh key.
    KeyReused,
    /// `replaces` does not name the device's current certificate; order without it.
    NotCurrent,
    /// The certificate `replaces` names is not due for renewal yet.
    TooEarly,
    /// The certificate `replaces` names was revoked; drop it and order without it.
    CertificateRevoked,
    Internal,
    #[serde(other)]
    Other,
}

/// The JSON body of every error the relay answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        CertificateState, CertificateStatus, ErrorBody, ErrorCode, RenewalWindow, certificate_path,
        device_path,
    };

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

    #[test_case(r#"{"state":"revoked"}"#, CertificateState::Revoked ; "known")]
    #[test_case(r#"{"state":"from_a_newer_relay"}"#, CertificateState::Unknown ; "unknown")]
    fn certificate_status_decodes_states(json: &str, state: CertificateState) {
        assert_eq!(
            serde_json::from_str::<CertificateStatus>(json)
                .unwrap()
                .state,
            state
        );
    }

    #[test_case(r#"{"code":"order_pending","message":"busy"}"#, ErrorCode::OrderPending ; "known")]
    #[test_case(r#"{"code":"from_a_newer_relay","message":"busy"}"#, ErrorCode::Other ; "unknown")]
    fn error_body_decodes_codes(json: &str, code: ErrorCode) {
        assert_eq!(serde_json::from_str::<ErrorBody>(json).unwrap().code, code);
    }

    #[test]
    fn paths_name_the_device() {
        assert_eq!(device_path("abc"), "/v1/devices/abc");
        assert_eq!(certificate_path("abc"), "/v1/devices/abc/certificate");
    }
}
