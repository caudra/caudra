//! Request and response bodies of the relay's signed HTTP API.

use serde::{Deserialize, Serialize};

use crate::{key::PublicKey, label::LabelHash};

pub const DEFAULT_DEVICE_ZONE: &str = "d.caudra.net";
pub const PATH_DEVICES: &str = "/v1/devices";
pub const PATH_REGISTER_CHALLENGE: &str = "/v1/register/challenge";
pub const PATH_TUNNEL: &str = "/v1/tunnel";
pub const PATH_HEALTH: &str = "/healthz";
/// How many times a device may replace its label in any 24 hours, which bounds the former
/// labels an issuer keeps for abuse reports.
pub const LABEL_CHANGES_PER_DAY: u32 = 4;

pub fn device_path(id: &str) -> String {
    format!("{PATH_DEVICES}/{id}")
}

pub fn certificate_path(id: &str) -> String {
    format!("{PATH_DEVICES}/{id}/certificate")
}

/// `PUT` a [`LabelRequest`] here to set or replace the device's label.
pub fn label_path(id: &str) -> String {
    format!("{PATH_DEVICES}/{id}/label")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub public_key: PublicKey,
    /// Required for a key the relay does not know yet; a known key registers without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<RegistrationWork>,
    /// The hash of the device's [`crate::label::Label`]. Required for a new key, and for a
    /// known key it replaces the one the relay holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_hash: Option<LabelHash>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelRequest {
    pub label_hash: LabelHash,
}

/// The answer to `POST` [`PATH_REGISTER_CHALLENGE`]: solve it with [`crate::work::solve`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrationChallenge {
    /// Opaque, single use, and sealed by the issuer.
    pub nonce: String,
    pub bits: u8,
    /// Unix seconds after which the issuer refuses the nonce.
    pub expires: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrationWork {
    pub nonce: String,
    pub counter: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// `<name>.<location>.<device zone>`, below which the device answers at its label.
    pub host: String,
    /// Whether the relay holds a label hash for the device. Devices registered before labels
    /// have none and set one.
    #[serde(default)]
    pub label_set: bool,
    /// Unix seconds until which the relay refuses client networks it has not seen in the last
    /// day, because the device reached its cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_networks_capped_until: Option<u64>,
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
    /// A new key must carry proof of work; fetch a challenge and solve it.
    WorkRequired,
    /// The work's nonce is unknown, expired, used, or the work is too little; fetch a new one.
    InvalidWork,
    /// A new key must name the hash of its label. A client that predates labels must upgrade.
    LabelRequired,
    /// The device replaced its label as often as a day allows; keep the current one and try
    /// again later.
    LabelChangeLimit,
    /// An operator or the abuse checks suspended the device. The body carries `reason` and
    /// `contact`, and the device must not register again on its own.
    Suspended,
    /// The client network may not register devices.
    Banned,
    /// The location takes no new devices for now; existing devices keep working.
    RegistrationClosed,
    Internal,
    #[serde(other)]
    Other,
}

/// Why a device was suspended. A reason this build does not know decodes as
/// [`SuspensionReason::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuspensionReason {
    Phishing,
    Malware,
    C2,
    Report,
    Cap,
    #[serde(other)]
    Other,
}

/// The JSON body of every error the relay answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    /// Set with [`ErrorCode::Suspended`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SuspensionReason>,
    /// Where to appeal, set with [`ErrorCode::Suspended`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        CertificateState, CertificateStatus, ErrorBody, ErrorCode, RenewalWindow, SuspensionReason,
        certificate_path, device_path, label_path,
    };

    const CONTACT: &str = "abuse@caudra.ai";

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

    #[test_case(r#"{"code":"suspended","message":"suspended","reason":"c2","contact":"abuse@caudra.ai"}"#, SuspensionReason::C2 ; "known")]
    #[test_case(r#"{"code":"suspended","message":"suspended","reason":"from_a_newer_relay","contact":"abuse@caudra.ai"}"#, SuspensionReason::Other ; "unknown")]
    fn error_body_decodes_suspensions(json: &str, reason: SuspensionReason) {
        let body = serde_json::from_str::<ErrorBody>(json).unwrap();
        assert_eq!(
            (body.code, body.reason, body.contact.as_deref()),
            (ErrorCode::Suspended, Some(reason), Some(CONTACT))
        );
    }

    #[test]
    fn paths_name_the_device() {
        assert_eq!(device_path("abc"), "/v1/devices/abc");
        assert_eq!(certificate_path("abc"), "/v1/devices/abc/certificate");
        assert_eq!(label_path("abc"), "/v1/devices/abc/label");
    }
}
