//! `POST /api/devices/invitations`: a signed-in browser signs in another
//! device with the links `caudra serve pair` prints, and their QR codes.
//! `GET /api/devices/invitations/{pairing}` tells whoever minted a code
//! what became of it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::auth::{LOGIN_CODE_LIFETIME, PairingId, PairingState, Principal, unauthorized};
use crate::client::Client;
use crate::events::STOPPING;
use crate::interfaces::PairChoice;
use crate::link::{duration_ms, now_ms};
use crate::qr::{self, QrView};
use crate::routes::AppState;
use crate::{ServeError, ServeRecord, no_pair_line};

pub(crate) const DEVICE_INVITATIONS_PATH: &str = "/api/devices/invitations";
pub(crate) const DEVICE_INVITATION_PATH: &str = "/api/devices/invitations/{pairing}";
const PAIRING_SEGMENT: &str = "{pairing}";
/// How long a watcher waits for a pending code to settle before it hears it
/// is still pending, below the idle limits of the tunnel and of proxies.
pub(crate) const PAIRING_WAIT: Duration = Duration::from_secs(25);
const NO_CODE: &str = "The server could not mint a sign-in code; see the server's log\n";
const UNKNOWN_PAIRING: &str = "No sign-in link with this id is yours to watch\n";

/// One sign-in code, as a link at each address the server answers at, the
/// likeliest first, so whichever device opens one first spends them all.
#[derive(Serialize, Deserialize)]
pub(crate) struct DevicePairing {
    pub links: Vec<PairLink>,
    /// What tells what becomes of the code.
    pub pairing: PairingId,
    /// UTC milliseconds.
    pub expires_at: u64,
    /// Why no other device reaches the server, and how to rebind it, when
    /// every link is on loopback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<String>,
    /// What stands in for the `caudra connect` link while its browser
    /// address waits for its certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_waiting: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PairLink {
    #[serde(flatten)]
    pub choice: PairChoice,
    pub qr: QrView,
}

pub(crate) async fn invite(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let connect = state.connect.link();
    let minted = match state.auth.mint_login_code_by(&principal, Instant::now()) {
        Ok(Some(minted)) => minted
            .code
            .pair_choices(&state.pair_interfaces, connect.as_ref())
            .into_iter()
            .map(|choice| {
                let qr = qr::view(&choice.url).map_err(|error| error.to_string())?;
                Ok(PairLink { choice, qr })
            })
            .collect::<Result<Vec<_>, String>>()
            .map(|links| (links, minted.pairing)),
        Ok(None) => return unauthorized(),
        Err(error) => Err(error.to_string()),
    };
    match minted {
        Ok((links, pairing)) => {
            tracing::info!(
                ?principal,
                links = links.len(),
                "minted a sign-in code for another device"
            );
            let advice = links
                .iter()
                .all(|link| link.choice.is_loopback())
                .then(|| no_pair_line(state.listens_beyond_loopback));
            Json(DevicePairing {
                links,
                pairing,
                expires_at: now_ms() + duration_ms(LOGIN_CODE_LIFETIME),
                advice,
                connect_waiting: connect
                    .filter(|connect| !connect.certified)
                    .map(|connect| connect.waiting_line()),
            })
            .into_response()
        }
        Err(error) => {
            tracing::error!(%error, "could not mint a sign-in code for another device");
            (StatusCode::INTERNAL_SERVER_ERROR, NO_CODE).into_response()
        }
    }
}

/// What became of the code `pairing` names, once it settles or after
/// [`PAIRING_WAIT`]. A code another device minted reads as unknown.
pub(crate) async fn watch(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(pairing): Path<String>,
) -> Response {
    let Some(closed) = state.auth.closer(&principal) else {
        return unauthorized();
    };
    let unknown = || (StatusCode::NOT_FOUND, UNKNOWN_PAIRING).into_response();
    let Ok(pairing) = PairingId::try_from(pairing) else {
        return unknown();
    };
    tokio::select! {
        () = closed.cancelled() => match state.stop.is_cancelled() {
            true => (StatusCode::SERVICE_UNAVAILABLE, STOPPING).into_response(),
            false => unauthorized(),
        },
        told = state.auth.pairing_state(&pairing, &principal, PAIRING_WAIT) => match told {
            Some(told) => Json(told).into_response(),
            None => unknown(),
        },
    }
}

pub(crate) fn pairing_path(pairing: &PairingId) -> String {
    DEVICE_INVITATION_PATH.replace(PAIRING_SEGMENT, &pairing.to_string())
}

/// Waits until the code `pairing` names, from the server `record` names,
/// is spent or runs out.
pub fn settled_pairing(
    record: &ServeRecord,
    pairing: &PairingId,
) -> Result<PairingState, ServeError> {
    let client = Client::new()?;
    loop {
        match client.pairing(record, pairing)? {
            PairingState::Pending => {}
            settled => return Ok(settled),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use http::Method;
    use test_case::test_case;

    use super::*;
    use crate::auth::{LOGIN_FRAGMENT, random_token};
    use crate::instance::ServerUrl;
    use crate::interfaces::pair_interfaces;
    use crate::test_server::{Reply, TestServer};
    use crate::{LOOPBACK_ONLY, NO_REACHABLE_ADDRESS, REBIND_ADVICE};

    const NOT_AN_ID: &str = "not-an-id";

    fn invite(server: &TestServer, token: &str) -> Reply {
        server.send(Method::POST, DEVICE_INVITATIONS_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    /// Loopback is the last link, so a loopback bind gets it alone, with
    /// the advice to rebind.
    #[test_case(Ipv4Addr::LOCALHOST.into(), Some(LOOPBACK_ONLY) ; "loopback_bind")]
    #[test_case(Ipv4Addr::UNSPECIFIED.into(), None ; "wildcard_bind")]
    fn invitation_signs_in_one_device_once_at_each_interface(ip: IpAddr, why: Option<&str>) {
        let server = TestServer::start_bound(ip);
        let token = server.device_token();

        let reply = invite(&server, &token);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let pairing: DevicePairing = serde_json::from_str(&reply.body).unwrap();
        let port = server.server.url().addr().port();
        let interfaces = pair_interfaces(SocketAddr::new(ip, port), false);
        let addresses: Vec<SocketAddr> = pairing
            .links
            .iter()
            .map(|link| link.choice.address.parse().unwrap())
            .collect();
        let expected: Vec<SocketAddr> = interfaces
            .iter()
            .map(|interface| interface.address)
            .collect();
        assert_eq!(addresses, expected);
        let (_, code) = pairing.links[0]
            .choice
            .url
            .split_once(LOGIN_FRAGMENT)
            .unwrap();
        for link in &pairing.links {
            assert_eq!(
                link.choice.url,
                format!(
                    "{}{LOGIN_FRAGMENT}{code}",
                    ServerUrl::from(link.choice.address.parse::<SocketAddr>().unwrap())
                )
            );
            assert_eq!(link.qr, qr::view(&link.choice.url).unwrap());
        }
        let only_loopback = interfaces.len() == 1;
        let advice = why
            .or(only_loopback.then_some(NO_REACHABLE_ADDRESS))
            .map(|why| format!("{why} {REBIND_ADVICE}"));
        assert_eq!(pairing.advice, advice);
        assert_eq!(server.redeem(code).status, StatusCode::OK);
        assert_eq!(server.redeem(code).status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn invitation_needs_a_signed_in_browser() {
        let server = TestServer::start_bound(Ipv4Addr::UNSPECIFIED.into());

        let reply = server.send(Method::POST, DEVICE_INVITATIONS_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    fn watch(server: &TestServer, token: &str, pairing: &str) -> Reply {
        let path = DEVICE_INVITATION_PATH.replace(PAIRING_SEGMENT, pairing);
        server.send(Method::GET, &path, |request| request.bearer_auth(token))
    }

    #[test]
    fn its_minter_hears_who_signed_in_with_an_invitation() {
        let server = TestServer::start_bound(Ipv4Addr::UNSPECIFIED.into());
        let token = server.device_token();
        let pairing: DevicePairing = serde_json::from_str(&invite(&server, &token).body).unwrap();
        let (_, code) = pairing.links[0]
            .choice
            .url
            .split_once(LOGIN_FRAGMENT)
            .unwrap();
        assert_eq!(server.redeem(code).status, StatusCode::OK);

        let reply = watch(&server, &token, &pairing.pairing.to_string());

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let told: PairingState = serde_json::from_str(&reply.body).unwrap();
        assert!(matches!(told, PairingState::SignedIn { .. }), "{told:?}");
    }

    enum Asked {
        AnotherBrowsersInvitation,
        Unknown,
        NotAnId,
    }

    /// Another browser's invitation reads as one that never was.
    #[test_case(Asked::AnotherBrowsersInvitation ; "another_browsers_invitation")]
    #[test_case(Asked::Unknown ; "unknown_id")]
    #[test_case(Asked::NotAnId ; "not_an_id")]
    fn a_browser_watches_only_its_own_invitations(asked: Asked) {
        let server = TestServer::start_bound(Ipv4Addr::UNSPECIFIED.into());
        let minter = server.device_token();
        let pairing: DevicePairing = serde_json::from_str(&invite(&server, &minter).body).unwrap();
        let pairing = match asked {
            Asked::AnotherBrowsersInvitation => pairing.pairing.to_string(),
            Asked::Unknown => random_token().unwrap(),
            Asked::NotAnId => NOT_AN_ID.to_owned(),
        };

        let reply = watch(&server, &server.device_token(), &pairing);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, UNKNOWN_PAIRING);
    }
}
