//! What `caudra connect` asks the running server, and the lines it prints.

use std::path::Path;
use std::sync::Arc;

use caudra_config::ConnectConfig;
use caudra_config::connect::{LocationChoice, OWN_LOCATION_CONFLICT, RelayChoice};
use caudra_connect::api::LABEL_CHANGES_PER_DAY;
use http::Method;
use jiff::Timestamp;
use tokio::runtime::Builder;
use url::Url;

use super::api::{CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH, ConnectChange, Refusal};
use super::transparency::{MAX_ENTRIES, TransparencyStatus};
use super::{
    Connect, ConnectLink, ConnectRefusal, ConnectState, ConnectStatus, ENABLE_ANSWER_WITHIN,
    HTTPS_SCHEME, ROTATE_ANSWER_WITHIN, ROTATION_OFF, ROTATION_WITHOUT_ADDRESS, RelayNetwork,
    UNAVAILABLE,
};
use crate::client::Client;
use crate::instance::{REQUEST_TIMEOUT, Running};
use crate::{ServeError, ServeRecord, qr};

const SIGN_IN_LINE: &str =
    "Open this link on another device to sign it in, once, within 5 minutes:";
const LINK_LINE: &str =
    "Run this command where another Caudra process runs to link it, once, within 5 minutes:";
const LINK_COMMAND: &str = "caudra link";
const DISABLED_LINE: &str = "caudra connect is off. The device keeps its name and certificate, and caudra connect turns it on again.";
const FORGOTTEN_LINE: &str = "This device is forgotten. Its relay registration was revoked.";
const NO_REGISTRATION_LINE: &str = "This device is forgotten. No relay registration was kept.";
const RETIRING_LINE: &str = "This device is forgotten locally. Revocation is pending and caudra serve will retry it, even while connect is off.";
const MOVE_CONSEQUENCES: &str = "The relay assigns the new name after registration. Nodes that still reach this server over LAN or a tailnet learn the new address automatically. A node that reaches it only through connect needs a new invitation. Existing bookmarks and QR codes stop working.";
const MOVE_BACK_CONSEQUENCES: &str = "If the relay still knows the device this server kept at that location, the server returns to that address and its certificate, with no wait for a new certificate. Bookmarks and QR codes for that address then work again. Otherwise the server registers a new name there. Nodes that still reach this server over LAN or a tailnet learn the address automatically.";
const KEEPS_CURRENT: &str =
    "This server keeps its current address and certificate, and gets both back if it moves back.";
const AUTO_DESTINATION: &str = "<closest-location>";
const CAP_NOTICE: &str = "New client networks are refused until";
const KNOWN_NETWORKS: &str = "Networks already seen keep working.";
const ROTATION_CONSEQUENCES: &str = "The current address stops working once the relay accepts the new one. Its bookmarks and QR codes stop working, and browsers sign in again at the new address. Linked nodes get the new address automatically while they are linked, including nodes that reach this server only through connect.";
const ROTATED_LINE: &str = "caudra connect moved this server to a new address.";
const ROTATION_PENDING_LABEL: &str = "Address rotation pending:";
const FOREIGN_CERTIFICATE: &str =
    "Warning: a logged certificate for this device's name has a key this device never made.";
const TRUST_MODEL_URL: &str = "https://caudra.ai/docs/connect/#trust-model";
const TRUST_MODEL: &str = "This device did not order it. See";
const MORE_FOREIGN: &str = "more foreign certificates that expire sooner are not listed.";
const FLOODED_LOG: &str = "Warning: someone may be flooding the log for this device's name.";
const CHECKED_AT: &str = "Certificate Transparency: checked at";
const TRANSPARENCY_UNKNOWN: &str = "Certificate Transparency: unknown. The last check failed:";
const LAST_CHECK: &str = "The last full check succeeded at";

impl ServeRecord {
    pub fn connect_ready(&self) -> Result<bool, ServeError> {
        let status = Client::new()?.connect(self, Method::GET, CONNECT_PATH, REQUEST_TIMEOUT)?;
        Ok(phone_ready(&status, super::now()))
    }
}

fn phone_ready(status: &ConnectStatus, now: u64) -> bool {
    status.state == ConnectState::Online
        && status.host.is_some()
        && status
            .certificate_valid_until
            .is_some_and(|until| now < until)
}

/// Turns connect on in the running server, and answers its status, a link
/// that signs a browser in once the browser address has its certificate,
/// with its QR code when `qr_codes`, and a command that links a node.
pub fn connect_enable(
    running: &Running,
    qr_codes: bool,
    location: Option<LocationChoice>,
    expected_device_id: Option<String>,
) -> Result<String, ServeError> {
    let client = Client::new()?;
    let status = client
        .connect_change(
            &running.record,
            &ConnectChange {
                location,
                expected_device_id,
            },
            ENABLE_ANSWER_WITHIN,
        )
        .map_err(refused)?;
    let mut lines = status_lines(&status);
    if status.suspended.is_some() {
        return Err(ServeError::ConnectRefused { reason: lines });
    }
    let reply = client.login_code(&running.record, REQUEST_TIMEOUT)?;
    match reply.connect {
        Some(link) if link.certified => {
            let url = reply.code.connect_url(&link);
            lines.push_str(&format!("\n{SIGN_IN_LINE}\n{url}"));
            if qr_codes && let Some(code) = qr::terminal(&url) {
                lines.push_str(&format!("\n{code}"));
            }
        }
        Some(link) => lines.push_str(&format!("\n{}", link.waiting_line())),
        None => {}
    }
    if let (ConnectState::Online, Some(host)) = (status.state, &status.host) {
        match client.invite_node(&running.record, REQUEST_TIMEOUT) {
            Ok(invitation) => {
                let connect = invitation.urls.iter().find(|url| {
                    Url::parse(url).is_ok_and(|url| url.host_str() == Some(host.as_str()))
                });
                if let Some(url) = connect {
                    lines.push_str(&format!("\n{LINK_LINE}\n{LINK_COMMAND} '{url}'"));
                }
            }
            Err(error) => tracing::debug!(%error, "no node invitation for the connect address"),
        }
    }
    Ok(lines)
}

#[derive(Debug, PartialEq, Eq)]
pub struct ConnectPreview {
    pub device_id: Option<String>,
    pub message: Option<String>,
}

pub fn connect_location_change(
    running: Option<&Running>,
    state: &Path,
    config: ConnectConfig,
    location: Option<&LocationChoice>,
) -> Result<ConnectPreview, ServeError> {
    let zone = config.device_zone.clone();
    let own = match &config.relay {
        RelayChoice::Own(relay) => Some(relay.clone()),
        _ => None,
    };
    let status = match running {
        Some(running) => {
            Client::new()?.connect(&running.record, Method::GET, CONNECT_PATH, REQUEST_TIMEOUT)?
        }
        None => Connect::new(Some(config), RelayNetwork::from_env(), state, None).status(),
    };
    if !status.hosted && location.is_some_and(|location| *location != LocationChoice::Auto) {
        return Err(ServeError::ConnectRefused {
            reason: OWN_LOCATION_CONFLICT.to_owned(),
        });
    }
    if status.suspended.is_some() {
        return Err(ServeError::ConnectRefused {
            reason: status_lines(&status),
        });
    }
    let mut preview = ConnectPreview {
        device_id: status.device_id.clone(),
        message: None,
    };
    if status.host.is_none() && status.device_id.is_none() {
        return Ok(preview);
    }
    let moves = if status.hosted
        && let Some(location) = location
    {
        !status
            .device_location
            .as_ref()
            .is_some_and(|id| *location == LocationChoice::Auto || id == location.as_str())
    } else {
        status.move_required
    };
    if !moves {
        return Ok(preview);
    }
    let parks = status.hosted && status.device_location.is_some() && status.device_host.is_some();
    let current = match (status.host, status.device_host) {
        (Some(host), _) => format!("https://{host}"),
        (None, Some(device_host)) => device_host,
        (None, None) => format!(
            "the pending registration at {}",
            status.relay.as_deref().unwrap_or_default()
        ),
    };
    let effective = location.map(LocationChoice::as_str).unwrap_or_else(|| {
        if status.location_auto {
            AUTO_DESTINATION
        } else {
            status
                .location
                .as_ref()
                .map_or(AUTO_DESTINATION, |location| location.id.as_str())
        }
    });
    let destination = if status.hosted {
        let location = if effective == LocationChoice::Auto.as_str() {
            AUTO_DESTINATION
        } else {
            effective
        };
        format!("https://<new-label>.<new-name>.{location}.{zone}")
    } else {
        format!(
            "https://<new-label>.<new-name>.{zone} through {}",
            own.map_or_else(
                || status.relay.unwrap_or_default(),
                |relay| relay.to_string()
            )
        )
    };
    let back = status
        .kept
        .iter()
        .find(|kept| status.hosted && kept.location == effective);
    let mut message = match back {
        Some(kept) => format!(
            "Move from {current} back to {HTTPS_SCHEME}{}?\n{MOVE_BACK_CONSEQUENCES}",
            kept.host
        ),
        None => format!("Move from {current} to {destination}?\n{MOVE_CONSEQUENCES}"),
    };
    if parks {
        message.push_str(&format!(" {KEEPS_CURRENT}"));
    }
    preview.message = Some(message);
    Ok(preview)
}

/// What `caudra connect status` prints for the running server.
pub fn connect_status(running: &Running) -> Result<String, ServeError> {
    Client::new()?
        .connect(&running.record, Method::GET, CONNECT_PATH, REQUEST_TIMEOUT)
        .map(|status| status_lines(&status))
        .map_err(refused)
}

/// Closes the running server's tunnel, keeping the device.
pub fn connect_disable(running: &Running) -> Result<String, ServeError> {
    Client::new()?
        .connect(
            &running.record,
            Method::POST,
            CONNECT_DISABLE_PATH,
            REQUEST_TIMEOUT,
        )
        .map(|status| {
            if status.suspended.is_some() {
                status_lines(&status)
            } else {
                DISABLED_LINE.to_owned()
            }
        })
        .map_err(refused)
}

/// What `caudra connect rotate` asks before it changes the address, or why
/// the running server cannot rotate it.
pub fn connect_rotation_preview(running: &Running) -> Result<String, ServeError> {
    let status = Client::new()?
        .connect(&running.record, Method::GET, CONNECT_PATH, REQUEST_TIMEOUT)
        .map_err(refused)?;
    let reason = match (&status.suspended, status.state, &status.host) {
        (Some(_), _, _) => status_lines(&status),
        (None, ConnectState::Unavailable, _) => UNAVAILABLE.trim_end().to_owned(),
        (None, ConnectState::Off, _) => ROTATION_OFF.to_owned(),
        (None, _, None) => ROTATION_WITHOUT_ADDRESS.to_owned(),
        (None, _, Some(host)) => {
            return Ok(format!(
                "Move {HTTPS_SCHEME}{host} to a new secret address?\n{ROTATION_CONSEQUENCES}"
            ));
        }
    };
    Err(ServeError::ConnectRefused { reason })
}

/// Gives the running server's device a new secret address, and answers its
/// status, which says when the new address still waits for the relay.
pub fn connect_rotate(running: &Running) -> Result<String, ServeError> {
    Client::new()?
        .connect(
            &running.record,
            Method::POST,
            CONNECT_ROTATE_PATH,
            ROTATE_ANSWER_WITHIN,
        )
        .map(|status| rotation_lines(&status))
        .map_err(refused)
}

/// What a rotation answers: that the server moved only when connect still
/// runs at the new address, since one that ended after a stop moved nothing.
fn rotation_lines(status: &ConnectStatus) -> String {
    let lines = status_lines(status);
    if status.is_active() && status.rotation_pending.is_none() {
        format!("{ROTATED_LINE}\n{lines}")
    } else {
        lines
    }
}

/// Retires the device through the server, or locally with one revocation attempt.
pub fn connect_forget(
    running: Option<&Running>,
    state: &Path,
    config: ConnectConfig,
) -> Result<String, ServeError> {
    if let Some(running) = running {
        return Client::new()?
            .connect(
                &running.record,
                Method::DELETE,
                CONNECT_PATH,
                REQUEST_TIMEOUT,
            )
            .map(|status| {
                if status.retirement_queued {
                    RETIRING_LINE
                } else {
                    NO_REGISTRATION_LINE
                }
                .to_owned()
            })
            .map_err(refused);
    }
    let connect = Connect::new(Some(config), RelayNetwork::from_env(), state, None);
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let control = Arc::clone(&connect.control).lock_owned().await;
            let (control, earlier) = connect
                .store_work(control, |store| {
                    Ok(store
                        .retirements()?
                        .into_iter()
                        .map(|device| device.id)
                        .collect::<Vec<_>>())
                })
                .await?;
            drop(control);
            let queued = connect.forget().await?.retirement_queued;
            if !queued {
                return Ok((false, false));
            }
            let control = Arc::clone(&connect.control).lock_owned().await;
            let (control, retiring) = connect
                .store_work(control, move |store| {
                    Ok(store
                        .retirements()?
                        .into_iter()
                        .filter(|device| !earlier.contains(&device.id))
                        .collect::<Vec<_>>())
                })
                .await?;
            drop(control);
            let mut pending = retiring.is_empty();
            for mut device in retiring {
                if let Err(error) = connect.retry_retirement(&mut device).await {
                    connect.store.warn_retirement(&device.path, &error);
                    pending = true;
                }
            }
            Ok::<_, ConnectRefusal>((true, pending))
        })
        .map(|(registered, pending)| {
            if pending {
                RETIRING_LINE
            } else if registered {
                FORGOTTEN_LINE
            } else {
                NO_REGISTRATION_LINE
            }
            .to_owned()
        })
        .map_err(|refusal| ServeError::ConnectRefused {
            reason: refusal.to_string(),
        })
}

/// What `[connect] direct` does while the tunnel is online, then a line for
/// each public kind of address it lacks and why.
fn direct_lines(status: &ConnectStatus) -> String {
    if !status.direct {
        return "Direct: off.".to_owned();
    }
    let mut lines = if status.direct_candidates.is_empty() {
        "Direct: on, with no address found.".to_owned()
    } else {
        let addresses: Vec<String> = status
            .direct_candidates
            .iter()
            .map(|candidate| format!("{} ({})", candidate.address, candidate.via.label()))
            .collect();
        format!("Direct: on at {}.", addresses.join(", "))
    };
    for missing in &status.direct_missing {
        lines.push('\n');
        lines.push_str(missing.label());
    }
    lines
}

/// How many linked nodes and devices reach the server directly and through
/// the relay, when the status counted them.
fn peers_line(status: &ConnectStatus) -> Option<String> {
    status.peers.as_ref().map(|peers| {
        format!(
            "Connected now: {} direct, {} through the relay.",
            peers.direct, peers.relayed
        )
    })
}

fn status_lines(status: &ConnectStatus) -> String {
    if let Some(suspension) = &status.suspended {
        return suspension.to_string();
    }
    let relay = status.relay.as_deref().unwrap_or_default();
    let address = status
        .host
        .as_ref()
        .map(|host| {
            ConnectLink {
                host: host.clone(),
                certified: false,
            }
            .url()
        })
        .unwrap_or_default();
    let mut lines = match status.state {
        ConnectState::Unavailable => UNAVAILABLE.trim_end().to_owned(),
        ConnectState::Off => "caudra connect is off.".to_owned(),
        ConnectState::Registering => format!("caudra connect is registering with {relay}."),
        ConnectState::Connecting if status.host.is_none() => {
            format!("caudra connect is dialling {relay}.")
        }
        ConnectState::Connecting => format!("caudra connect is dialling {relay} for {address}."),
        ConnectState::Online if status.host.is_none() => "caudra connect is online.".to_owned(),
        ConnectState::Online => format!("caudra connect is online at {address}."),
    };
    if status.label_pending && status.is_active() {
        lines.push_str(&format!("\n{}", label_pending_line()));
    }
    if let Some(reason) = status
        .rotation_pending
        .as_ref()
        .filter(|_| status.is_active())
    {
        lines.push_str(&format!("\n{ROTATION_PENDING_LABEL} {reason}"));
    }
    if let Some(refused) = &status.rotation_refused {
        lines.push_str(&format!("\n{refused}"));
    }
    if let Some(location) = &status.location {
        let selected = if status.location_auto {
            " (chosen automatically)"
        } else {
            ""
        };
        lines.push_str(&format!("\nLocation: {}{selected}.", location.name));
    }
    if let (Some(transport), Some(http3)) = (status.tunnel_transport, status.http3) {
        lines.push_str(&format!(
            "\nTunnel: {}. HTTP/3: {}.",
            transport.label(),
            http3.label()
        ));
        lines.push_str(&format!("\n{}", direct_lines(status)));
        if let Some(peers) = peers_line(status) {
            lines.push_str(&format!("\n{peers}"));
        }
    }
    if status.host.is_some() {
        match status
            .certificate_valid_until
            .and_then(|until| Timestamp::from_millisecond(i64::try_from(until).ok()?).ok())
        {
            Some(until) => lines.push_str(&format!("\nIts certificate is valid until {until}.")),
            None => lines
                .push_str("\nBrowsers wait for its certificate. Linked nodes reach it meanwhile."),
        }
    }
    if let Some(error) = &status.tunnel_error {
        lines.push_str(&format!("\nTunnel error: {error}"));
    }
    if let Some(error) = &status.certificate_error {
        lines.push_str(&format!("\nCertificate error: {error}"));
    }
    if let Some(until) = status
        .client_networks_capped_until
        .and_then(|until| Timestamp::from_millisecond(i64::try_from(until).ok()?).ok())
        .filter(|until| *until > Timestamp::now())
    {
        lines.push_str(&format!("\n{CAP_NOTICE} {until}. {KNOWN_NETWORKS}"));
    }
    lines.push_str(&transparency_lines(&status.transparency));
    lines
}

/// What the Certificate Transparency watch found: each foreign certificate,
/// whether the log looks flooded, then when the last full check succeeded,
/// or that the state is unknown.
fn transparency_lines(transparency: &TransparencyStatus) -> String {
    let mut lines = String::new();
    for foreign in &transparency.foreign {
        lines.push_str(&format!(
            "\n{FOREIGN_CERTIFICATE} Serial {}, issued by {}, valid from {} until {}: {}",
            printable(&foreign.serial),
            printable(&foreign.issuer),
            moment(foreign.not_before),
            moment(foreign.not_after),
            foreign.link
        ));
    }
    if transparency.omitted > 0 {
        lines.push_str(&format!("\n{} {MORE_FOREIGN}", transparency.omitted));
    }
    if !transparency.foreign.is_empty() {
        lines.push_str(&format!("\n{TRUST_MODEL} {TRUST_MODEL_URL}"));
    }
    if let Some(listed) = transparency.overflow {
        lines.push_str(&format!(
            "\n{FLOODED_LOG} It lists {listed} certificates, so each check reads only the newest {MAX_ENTRIES}. See {TRUST_MODEL_URL}"
        ));
    }
    match (&transparency.error, transparency.checked_at) {
        (Some(error), checked_at) => {
            lines.push_str(&format!("\n{TRANSPARENCY_UNKNOWN} {error}."));
            if let Some(at) = checked_at {
                lines.push_str(&format!(" {LAST_CHECK} {}.", moment(at)));
            }
        }
        (None, Some(at)) => lines.push_str(&format!("\n{CHECKED_AT} {}.", moment(at))),
        (None, None) => {}
    }
    lines
}

/// Text from the log with its control characters dropped, so a certificate
/// field cannot rewrite the terminal it prints to.
fn printable(logged: &str) -> String {
    logged
        .chars()
        .filter(|character| !character.is_control())
        .collect()
}

fn moment(milliseconds: u64) -> String {
    i64::try_from(milliseconds)
        .ok()
        .and_then(|milliseconds| Timestamp::from_millisecond(milliseconds).ok())
        .map_or_else(|| milliseconds.to_string(), |moment| moment.to_string())
}

/// Why an active connect shows no address.
fn label_pending_line() -> String {
    format!(
        "Waiting for the relay to accept a new address. The relay takes {LABEL_CHANGES_PER_DAY} label changes a day, and this server tries again later."
    )
}

/// The reason the server's connect answered, as the error to print.
fn refused(error: ServeError) -> ServeError {
    match error {
        ServeError::Refused { said, .. }
            if let Ok(refusal) = serde_json::from_str::<Refusal>(&said) =>
        {
            ServeError::ConnectRefused {
                reason: refusal.error,
            }
        }
        error => error,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::process;
    use std::sync::Arc;
    use std::thread;

    use axum::Router;
    use caudra_config::ConnectConfig;
    use caudra_config::config_file::{CONFIG_FILE, load_global_config};
    use caudra_config::connect::{
        LocationChoice, OWN_LOCATION_CONFLICT, RelayChoice, set_connect_enabled,
    };
    use caudra_connect::api::{DEFAULT_DEVICE_ZONE, SuspensionReason};
    use caudra_connect::location::{EU_LOCATION_ID, HOSTED_LOCATIONS, Location, US_LOCATION_ID};
    use http::StatusCode;
    use jiff::Timestamp;
    use test_case::test_case;
    use tokio::runtime::Builder;
    use tokio_util::sync::CancellationToken;

    use super::{
        AUTO_DESTINATION, CAP_NOTICE, CHECKED_AT, Connect, ConnectState, ConnectStatus,
        FLOODED_LOG, FOREIGN_CERTIFICATE, FORGOTTEN_LINE, HTTPS_SCHEME, KEEPS_CURRENT,
        KNOWN_NETWORKS, MORE_FOREIGN, MOVE_BACK_CONSEQUENCES, MOVE_CONSEQUENCES,
        NO_REGISTRATION_LINE, RETIRING_LINE, ROTATED_LINE, ROTATION_PENDING_LABEL, Refusal,
        RelayNetwork, TRANSPARENCY_UNKNOWN, TRUST_MODEL, TRUST_MODEL_URL, TransparencyStatus,
        connect_forget, connect_location_change, label_pending_line, phone_ready, refused,
        rotation_lines, status_lines, transparency_lines,
    };
    use crate::ServeError;
    use crate::connect::direct::{
        DirectCandidate, DirectMissing, NO_IPV6, RELAY_UNREPORTED, TUNNEL_NOT_QUIC,
    };
    use crate::connect::quic::{Http3State, TunnelTransport};
    use crate::connect::store::{PendingRegistration, Store, StoredDevice, private_state};
    use crate::connect::transparency::ForeignCertificate;
    use crate::connect::{
        PeerPaths, ROTATION_LIMIT, RefusalReason, SUSPENDED_DEVICE, SUSPENSION_LABEL, Suspension,
    };
    use crate::route::DirectVia;

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const PEERS_COUNTED: &str = "Connected now: 1 direct, 2 through the relay.";
    const RELAY: &str = "https://relay.caudra.net/";
    const VALID_UNTIL: u64 = 1_806_537_600_000;
    const CERTIFICATE_LINE: &str = "Its certificate is valid until 2027-04-01T00:00:00Z.";
    const WAITING_LINE: &str = "Browsers wait for its certificate.";
    const DEVICE_NAME: &str = "quiet-otter-7f3k";
    const LOOPBACK: &str = "127.0.0.1:0";
    const UNAVAILABLE_RESPONSE: &[u8] =
        b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    const REVOKED_RESPONSE: &[u8] =
        b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    const CONTACT: &str = "abuse@caudra.ai";
    const SUSPENSION_MESSAGE: &str = "This device was reported for phishing.";
    const CAP_DURATION: u64 = 60_000;
    const REFUSED_ROTATION: &str =
        "The relay refused the new address: relay too old. Rotate again.";
    const FOREIGN_SERIAL: &str = "03a1b2c3";
    const FOREIGN_ISSUER: &str = "C=US, O=Let's Encrypt, CN=R11";
    const FOREIGN_LINK: &str = "https://crt.sh/?id=42";
    const SEARCH_FAILED: &str = "the certificate transparency search answered HTTP 502";
    const FLOODED_COUNT: usize = 9_000;
    const OMITTED_FOREIGN: usize = 3;
    const FLOODED_COUNT_TEXT: &str = "9000";
    const SPOOFING_ISSUER: &str = "CN=R11\u{1b}[2K\rCertificate Transparency: checked at";
    const CARRIAGE_RETURN: char = '\r';

    #[test_case(RefusalReason::Suspended ; "suspension_conflict")]
    #[test_case(RefusalReason::Busy ; "busy")]
    fn a_refusal_is_a_cli_error_not_a_success_status(reason: RefusalReason) {
        let said = serde_json::to_string(&Refusal {
            error: SUSPENSION_MESSAGE.into(),
            reason,
        })
        .unwrap();
        let error = refused(ServeError::Refused {
            pid: process::id(),
            status: StatusCode::CONFLICT,
            said,
        });
        assert!(
            matches!(error, ServeError::ConnectRefused { reason } if reason == SUSPENSION_MESSAGE)
        );
    }

    #[test_case((); "suspended")]
    fn suspension_status_and_offline_enable_explain_forget(_: ()) {
        let mut suspended = status(ConnectState::Off, None);
        let suspension = Suspension {
            reason: SuspensionReason::Phishing,
            contact: CONTACT.into(),
            message: SUSPENSION_MESSAGE.into(),
            time: VALID_UNTIL,
        };
        suspended.suspended = Some(suspension.clone());
        let lines = status_lines(&suspended);
        assert!(lines.contains(SUSPENSION_LABEL));
        assert!(lines.contains(SUSPENSION_MESSAGE));
        assert!(lines.contains(suspension.reason_label()));
        assert!(lines.contains(CONTACT));
        assert!(lines.contains(SUSPENDED_DEVICE));
        assert!(!lines.contains(WAITING_LINE));
        let state = private_state();
        Store::new(state.path())
            .save_suspension(&suspension)
            .unwrap();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Own(RELAY.parse().unwrap()),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };
        let error = connect_location_change(None, state.path(), config, None).unwrap_err();
        assert!(error.to_string().contains(SUSPENSION_LABEL));
        assert!(error.to_string().contains(SUSPENDED_DEVICE));
    }

    #[test_case(true; "future")]
    #[test_case(false; "expired")]
    fn cap_status_shows_the_expiry_only_in_the_future(future: bool) {
        let mut capped = status(ConnectState::Online, None);
        capped.client_networks_capped_until = Some(if future {
            u64::try_from(Timestamp::now().as_millisecond()).unwrap() + CAP_DURATION
        } else {
            0
        });
        assert_eq!(status_lines(&capped).contains(CAP_NOTICE), future);
        assert_eq!(status_lines(&capped).contains(KNOWN_NETWORKS), future);
    }

    #[test_case((); "unrelated_retirement")]
    fn offline_forget_does_not_claim_to_revoke_an_unrelated_retirement(_: ()) {
        let state = private_state();
        let store = Store::new(state.path());
        store.device_key().unwrap();
        store
            .save_registration(Some(&PendingRegistration {
                relay: RELAY.parse().unwrap(),
                location: None,
                sent: false,
            }))
            .unwrap();
        store.retire(0).unwrap();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Auto),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };
        assert_eq!(
            connect_forget(None, state.path(), config).unwrap(),
            NO_REGISTRATION_LINE
        );
        assert_eq!(store.retirements().unwrap().len(), 1);
    }

    #[test_case(None, LocationChoice::Us, false; "new_device")]
    #[test_case(Some(EU_LOCATION_ID), LocationChoice::Eu, false; "same_location")]
    #[test_case(Some(EU_LOCATION_ID), LocationChoice::Auto, false; "auto_keeps_location")]
    #[test_case(Some(EU_LOCATION_ID), LocationChoice::Us, true; "different_location")]
    #[test_case(Some("legacy"), LocationChoice::Auto, true; "legacy_moves_to_auto")]
    fn offline_location_change_previews_only_moves(
        kept: Option<&str>,
        choice: LocationChoice,
        moves: bool,
    ) {
        let state = private_state();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Auto),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };
        let host = kept.map(|id| {
            let location = HOSTED_LOCATIONS.iter().find(|location| location.id == id);
            let device = StoredDevice {
                id: DEVICE_NAME.into(),
                name: DEVICE_NAME.into(),
                host: location.map_or_else(
                    || HOST.into(),
                    |location| format!("{DEVICE_NAME}.{}.{DEFAULT_DEVICE_ZONE}", location.id),
                ),
                relay: location
                    .map_or(RELAY, |location| location.relay.as_ref())
                    .parse()
                    .unwrap(),
                location: location.map(|location| location.id.into()),
                label_hash: Some(Store::new(state.path()).label().unwrap().hash()),
            };
            Store::new(state.path()).save_device(&device).unwrap();
            device.host
        });
        let preview = connect_location_change(None, state.path(), config, Some(&choice)).unwrap();
        assert_eq!(preview.message.is_some(), moves);
        if let Some(preview) = preview.message {
            assert!(preview.contains(&host.unwrap()));
            assert!(preview.contains(MOVE_CONSEQUENCES));
            assert!(preview.contains(if choice == LocationChoice::Auto {
                AUTO_DESTINATION
            } else {
                choice.as_str()
            }));
            assert_eq!(
                preview.contains(KEEPS_CURRENT),
                kept == Some(EU_LOCATION_ID)
            );
        }
    }

    #[test]
    fn moving_back_previews_the_kept_address() {
        let state = private_state();
        let store = Store::new(state.path());
        let device_at = |location: &Location| {
            let device = StoredDevice {
                id: store.device_key().unwrap().device_id(),
                name: DEVICE_NAME.into(),
                host: format!("{DEVICE_NAME}.{}.{DEFAULT_DEVICE_ZONE}", location.id),
                relay: location.relay.parse().unwrap(),
                location: Some(location.id.into()),
                label_hash: Some(store.label().unwrap().hash()),
            };
            store.save_device(&device).unwrap();
            store.label().unwrap().address(&device.host)
        };
        let kept = device_at(&HOSTED_LOCATIONS[1]);
        store.park(US_LOCATION_ID, 0).unwrap();
        let current = device_at(&HOSTED_LOCATIONS[0]);
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Eu),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };

        let message =
            connect_location_change(None, state.path(), config, Some(&LocationChoice::Us))
                .unwrap()
                .message
                .unwrap();

        assert!(message.contains(&format!(
            "{HTTPS_SCHEME}{current} back to {HTTPS_SCHEME}{kept}?"
        )));
        assert!(message.contains(MOVE_BACK_CONSEQUENCES));
        assert!(message.contains(KEEPS_CURRENT));
        assert!(!message.contains(MOVE_CONSEQUENCES));
    }

    #[test_case(LocationChoice::Auto, false; "own_auto")]
    #[test_case(LocationChoice::Eu, true; "own_rejects_europe")]
    fn own_relay_location_change(choice: LocationChoice, refused: bool) {
        let state = private_state();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Own(RELAY.parse().unwrap()),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };
        let result = connect_location_change(None, state.path(), config, Some(&choice));
        if refused {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains(OWN_LOCATION_CONFLICT)
            );
        } else {
            assert_eq!(result.unwrap().message, None);
        }
    }

    #[test_case(LocationChoice::Auto, false; "fitting_pending")]
    #[test_case(LocationChoice::Us, true; "moving_pending")]
    fn pending_registration_preview_requires_confirmation_only_for_moves(
        choice: LocationChoice,
        moves: bool,
    ) {
        let state = private_state();
        let store = Store::new(state.path());
        let key = store.device_key().unwrap();
        store
            .save_registration(Some(&PendingRegistration {
                sent: true,
                relay: HOSTED_LOCATIONS[0].relay.parse().unwrap(),
                location: Some(EU_LOCATION_ID.into()),
            }))
            .unwrap();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Auto),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };
        let preview = connect_location_change(None, state.path(), config, Some(&choice)).unwrap();
        assert_eq!(preview.device_id, Some(key.device_id()));
        assert_eq!(preview.message.is_some(), moves);
        if let Some(message) = preview.message {
            assert!(message.contains(HOSTED_LOCATIONS[0].relay.as_ref()));
            assert!(message.contains(MOVE_CONSEQUENCES));
        }
    }

    #[test_case(ConnectState::Registering, Some(VALID_UNTIL), false; "registering")]
    #[test_case(ConnectState::Connecting, Some(VALID_UNTIL), false; "connecting")]
    #[test_case(ConnectState::Online, None, false; "certificate_pending")]
    #[test_case(ConnectState::Online, Some(VALID_UNTIL), true; "online_with_certificate")]
    fn connect_phone_readiness(state: ConnectState, until: Option<u64>, expected: bool) {
        assert_eq!(
            phone_ready(&status(state, until), VALID_UNTIL - 1),
            expected
        );
    }

    fn status(state: ConnectState, until: Option<u64>) -> ConnectStatus {
        ConnectStatus {
            state,
            retirement_queued: false,
            hosted: false,
            device_id: None,
            device_location: None,
            move_required: false,
            relay: Some(RELAY.to_owned()),
            location: None,
            location_auto: false,
            host: Some(HOST.to_owned()),
            device_host: None,
            certificate_valid_until: until,
            tunnel_error: None,
            certificate_error: None,
            suspended: None,
            client_networks_capped_until: None,
            label_pending: false,
            rotation_pending: None,
            rotation_refused: None,
            transparency: TransparencyStatus::default(),
            tunnel_transport: None,
            http3: None,
            direct: false,
            direct_candidates: Vec::new(),
            direct_missing: Vec::new(),
            peers: None,
            kept: Vec::new(),
        }
    }

    #[test_case(TunnelTransport::Quic, Http3State::On, "Tunnel: QUIC. HTTP/3: on." ; "quic_with_http3")]
    #[test_case(TunnelTransport::WebSocket, Http3State::RelayWithoutUdp, "Tunnel: WebSocket. HTTP/3: off: the relay takes no QUIC." ; "websocket_without_udp")]
    fn an_online_tunnel_says_what_carries_it(
        transport: TunnelTransport,
        http3: Http3State,
        said: &str,
    ) {
        let online = ConnectStatus {
            tunnel_transport: Some(transport),
            http3: Some(http3),
            ..status(ConnectState::Online, Some(VALID_UNTIL))
        };

        assert!(status_lines(&online).lines().any(|line| line == said));
    }

    #[test_case(false, &[], &[], &["Direct: off."] ; "off")]
    #[test_case(true, &[], &[], &["Direct: on, with no address found."] ; "no_address")]
    #[test_case(
        true,
        &[("[2001:db8::22]:41641", DirectVia::Ipv6), ("203.0.113.7:51234", DirectVia::Public)],
        &[],
        &["Direct: on at [2001:db8::22]:41641 (IPv6), 203.0.113.7:51234 (public address)."]
        ; "addresses"
    )]
    #[test_case(
        true,
        &[],
        &[DirectMissing::TunnelNotQuic],
        &["Direct: on, with no address found.", TUNNEL_NOT_QUIC]
        ; "tunnel_not_quic"
    )]
    #[test_case(
        true,
        &[],
        &[DirectMissing::RelayUnreported, DirectMissing::NoIpv6],
        &["Direct: on, with no address found.", RELAY_UNREPORTED, NO_IPV6]
        ; "relay_unreported_and_no_ipv6"
    )]
    #[test_case(
        true,
        &[("[2001:db8::22]:41641", DirectVia::Ipv6)],
        &[DirectMissing::RelayUnreported],
        &["Direct: on at [2001:db8::22]:41641 (IPv6).", RELAY_UNREPORTED]
        ; "relay_unreported"
    )]
    #[test_case(
        true,
        &[("203.0.113.7:51234", DirectVia::Public)],
        &[DirectMissing::NoIpv6],
        &["Direct: on at 203.0.113.7:51234 (public address).", NO_IPV6]
        ; "no_ipv6"
    )]
    #[test_case(
        true,
        &[("100.64.0.2:41641", DirectVia::Tailscale), ("192.168.1.20:41641", DirectVia::Lan)],
        &[DirectMissing::RelayUnreported, DirectMissing::NoIpv6],
        &["Direct: on at 100.64.0.2:41641 (Tailscale), 192.168.1.20:41641 (LAN).", RELAY_UNREPORTED, NO_IPV6]
        ; "nearby_only"
    )]
    fn an_online_tunnel_says_where_clients_reach_it_directly_and_why_not(
        direct: bool,
        candidates: &[(&str, DirectVia)],
        missing: &[DirectMissing],
        said: &[&str],
    ) {
        let online = ConnectStatus {
            tunnel_transport: Some(TunnelTransport::Quic),
            http3: Some(Http3State::On),
            direct,
            direct_candidates: candidates
                .iter()
                .map(|(address, via)| DirectCandidate {
                    address: address.parse().unwrap(),
                    via: *via,
                })
                .collect(),
            direct_missing: missing.to_vec(),
            ..status(ConnectState::Online, Some(VALID_UNTIL))
        };

        let lines = status_lines(&online);
        let direct_lines: Vec<&str> = lines
            .lines()
            .skip_while(|line| !line.starts_with("Direct:"))
            .take(said.len() + 1)
            .collect();
        assert_eq!(direct_lines[..said.len()], *said);
        let reasons = [TUNNEL_NOT_QUIC, RELAY_UNREPORTED, NO_IPV6];
        assert!(
            direct_lines
                .get(said.len())
                .is_none_or(|next| !reasons.contains(next))
        );
    }

    #[test]
    fn an_online_tunnel_counts_its_peers_when_the_status_did() {
        let online = ConnectStatus {
            tunnel_transport: Some(TunnelTransport::Quic),
            http3: Some(Http3State::On),
            direct: true,
            peers: Some(PeerPaths {
                direct: 1,
                relayed: 2,
            }),
            ..status(ConnectState::Online, Some(VALID_UNTIL))
        };

        assert!(
            status_lines(&online)
                .lines()
                .any(|line| line == PEERS_COUNTED)
        );
    }

    #[test_case(ConnectState::Online, "caudra connect is online." ; "online")]
    #[test_case(ConnectState::Connecting, "caudra connect is dialling https://relay.caudra.net/." ; "connecting")]
    fn a_pending_label_shows_no_address_and_says_why(state: ConnectState, said: &str) {
        let pending = ConnectStatus {
            host: None,
            label_pending: true,
            ..status(state, None)
        };

        let lines = status_lines(&pending);

        assert_eq!(
            lines.lines().take(2).collect::<Vec<_>>(),
            [said.to_owned(), label_pending_line()]
        );
    }

    #[test_case((); "relay_at_its_daily_limit")]
    fn a_waiting_rotation_keeps_the_current_address_and_says_why(_: ()) {
        let waiting = ConnectStatus {
            rotation_pending: Some(ROTATION_LIMIT.to_owned()),
            ..status(ConnectState::Online, Some(VALID_UNTIL))
        };

        let lines = status_lines(&waiting);

        assert_eq!(
            lines.lines().take(2).collect::<Vec<_>>(),
            [
                format!("caudra connect is online at https://{HOST}."),
                format!("{ROTATION_PENDING_LABEL} {ROTATION_LIMIT}")
            ]
        );
    }

    /// A rotation waits only while connect runs, so connect off says nothing of it.
    #[test_case((); "connect_off")]
    fn connect_off_says_nothing_of_a_waiting_rotation(_: ()) {
        let off = ConnectStatus {
            rotation_pending: Some(ROTATION_LIMIT.to_owned()),
            ..status(ConnectState::Off, Some(VALID_UNTIL))
        };

        assert!(!status_lines(&off).contains(ROTATION_PENDING_LABEL));
    }

    /// A rotation the relay refused stays in the status, connect on or off,
    /// until another rotation or forgetting the device clears it.
    #[test_case(ConnectState::Online ; "online")]
    #[test_case(ConnectState::Off ; "off")]
    fn a_refused_rotation_stays_in_the_status(state: ConnectState) {
        let refused = ConnectStatus {
            rotation_refused: Some(REFUSED_ROTATION.to_owned()),
            ..status(state, Some(VALID_UNTIL))
        };

        assert!(
            status_lines(&refused)
                .lines()
                .any(|line| line == REFUSED_ROTATION)
        );
    }

    /// Only a rotation connect still runs after says the server moved.
    #[test_case(ConnectState::Online, None, true ; "moved")]
    #[test_case(ConnectState::Online, Some(ROTATION_LIMIT), false ; "waiting_for_the_relay")]
    #[test_case(ConnectState::Off, None, false ; "ended_after_a_stop")]
    fn a_rotation_says_it_moved_the_server_only_while_connect_runs(
        state: ConnectState,
        pending: Option<&str>,
        moved: bool,
    ) {
        let answered = ConnectStatus {
            rotation_pending: pending.map(str::to_owned),
            ..status(state, Some(VALID_UNTIL))
        };

        assert_eq!(rotation_lines(&answered).starts_with(ROTATED_LINE), moved);
    }

    /// Each foreign certificate gets a warning, and a failed check says the
    /// state is unknown rather than clean, beside the last check that passed.
    #[test_case(false, None, None, &[CHECKED_AT] ; "clean")]
    #[test_case(true, None, None, &[FOREIGN_CERTIFICATE, FOREIGN_SERIAL, FOREIGN_ISSUER, FOREIGN_LINK, MORE_FOREIGN, TRUST_MODEL, TRUST_MODEL_URL, CHECKED_AT] ; "foreign")]
    #[test_case(false, Some(SEARCH_FAILED), None, &[TRANSPARENCY_UNKNOWN, SEARCH_FAILED] ; "unknown")]
    #[test_case(false, None, Some(FLOODED_COUNT), &[FLOODED_LOG, FLOODED_COUNT_TEXT, TRUST_MODEL_URL, CHECKED_AT] ; "flooded")]
    fn status_shows_the_transparency_watch(
        foreign: bool,
        error: Option<&str>,
        overflow: Option<usize>,
        said: &[&str],
    ) {
        let watched = ConnectStatus {
            transparency: TransparencyStatus {
                checked_at: Some(VALID_UNTIL),
                error: error.map(str::to_owned),
                overflow,
                foreign: foreign
                    .then(|| ForeignCertificate {
                        serial: FOREIGN_SERIAL.to_owned(),
                        issuer: FOREIGN_ISSUER.to_owned(),
                        not_before: VALID_UNTIL,
                        not_after: VALID_UNTIL,
                        link: FOREIGN_LINK.to_owned(),
                    })
                    .into_iter()
                    .collect(),
                omitted: if foreign { OMITTED_FOREIGN } else { 0 },
            },
            ..status(ConnectState::Online, Some(VALID_UNTIL))
        };

        let lines = status_lines(&watched);

        for said in said {
            assert!(lines.contains(said), "{lines}");
        }
        assert_eq!(lines.contains(FOREIGN_CERTIFICATE), foreign, "{lines}");
        assert_eq!(lines.contains(MORE_FOREIGN), foreign, "{lines}");
        assert_eq!(lines.contains(FLOODED_LOG), overflow.is_some(), "{lines}");
        assert_eq!(lines.contains(CHECKED_AT), error.is_none(), "{lines}");
    }

    #[test_case(SPOOFING_ISSUER ; "escape_sequence")]
    fn logged_fields_print_without_control_characters(issuer: &str) {
        let watched = TransparencyStatus {
            foreign: vec![ForeignCertificate {
                serial: format!("{FOREIGN_SERIAL}{CARRIAGE_RETURN}"),
                issuer: issuer.to_owned(),
                not_before: VALID_UNTIL,
                not_after: VALID_UNTIL,
                link: FOREIGN_LINK.to_owned(),
            }],
            ..TransparencyStatus::default()
        };

        let lines = transparency_lines(&watched);

        assert!(
            lines
                .lines()
                .all(|line| !line.chars().any(char::is_control)),
            "{lines:?}"
        );
        assert!(lines.contains(FOREIGN_SERIAL), "{lines:?}");
    }

    #[test_case(ConnectState::Online, Some(VALID_UNTIL), "online at https://quiet-otter-7f3k.d.caudra.net.", CERTIFICATE_LINE ; "online_with_a_certificate")]
    #[test_case(ConnectState::Connecting, None, "dialling https://relay.caudra.net/", WAITING_LINE ; "waiting_for_its_certificate")]
    fn status_names_the_address_and_its_certificate(
        state: ConnectState,
        until: Option<u64>,
        said: &str,
        certificate: &str,
    ) {
        let lines = status_lines(&status(state, until));

        assert!(lines.contains(said), "{lines}");
        assert!(lines.contains(certificate), "{lines}");
    }

    #[test_case(false, false, false; "no_registration")]
    #[test_case(true, false, false; "relay_unavailable")]
    #[test_case(true, true, false; "relay_confirmed")]
    #[test_case(true, true, true; "relay_confirmed_with_unrelated_retirement")]
    fn offline_forget_disables_connect_before_the_next_server_starts(
        registered: bool,
        revoked: bool,
        unrelated: bool,
    ) {
        let state = private_state();
        let store = Store::new(state.path());
        if unrelated {
            store.device_key().unwrap();
            store
                .save_registration(Some(&PendingRegistration {
                    relay: RELAY.parse().unwrap(),
                    location: None,
                    sent: false,
                }))
                .unwrap();
            store.retire(0).unwrap();
        }
        let request = registered.then(|| {
            let listener = TcpListener::bind(LOOPBACK).unwrap();
            let key = store.device_key().unwrap();
            store
                .save_device(&StoredDevice {
                    id: key.device_id(),
                    name: DEVICE_NAME.into(),
                    host: HOST.into(),
                    relay: format!("http://{}", listener.local_addr().unwrap())
                        .parse()
                        .unwrap(),
                    location: None,
                    label_hash: Some(store.label().unwrap().hash()),
                })
                .unwrap();
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("DELETE "));
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                stream
                    .write_all(if revoked {
                        REVOKED_RESPONSE
                    } else {
                        UNAVAILABLE_RESPONSE
                    })
                    .unwrap();
            })
        });
        let config_path = state.path().join(CONFIG_FILE);
        set_connect_enabled(&config_path, true).unwrap();
        let load = || {
            load_global_config(&config_path)
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .connect
        };
        assert!(load().enabled);
        assert_eq!(
            connect_forget(None, state.path(), load()).unwrap(),
            if registered && !revoked {
                RETIRING_LINE
            } else if revoked {
                FORGOTTEN_LINE
            } else {
                NO_REGISTRATION_LINE
            }
        );
        if let Some(request) = request {
            request.join().unwrap();
        }
        assert_eq!(
            store.retirements().unwrap().len(),
            usize::from(registered && !revoked) + usize::from(unrelated)
        );
        let saved = load();
        assert!(!saved.enabled);
        let restarted = Arc::new(Connect::new(
            Some(saved),
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        restarted.serve(
            Router::new(),
            CancellationToken::new(),
            runtime.handle().clone(),
        );
        assert!(restarted.running().is_none());
        assert!(restarted.store.device().unwrap().is_none());
        assert_eq!(restarted.status().state, ConnectState::Off);
    }
}
