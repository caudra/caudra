//! `POST /api/devices/invitations`: a signed-in browser signs in another
//! device with the links `caudra serve pair` prints, and their QR codes.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::auth::{LOGIN_CODE_LIFETIME, Principal};
use crate::link::{duration_ms, now_ms};
use crate::no_pair_line;
use crate::qr::{self, QrView};
use crate::routes::AppState;

pub(crate) const DEVICE_INVITATIONS_PATH: &str = "/api/devices/invitations";
const NO_CODE: &str = "The server could not mint a sign-in code; see the server's log\n";

/// One sign-in code, as a link for each address another device reaches the
/// server at, so whichever device opens one first spends them all.
#[derive(Serialize, Deserialize)]
pub(crate) struct DevicePairing {
    pub links: Vec<PairLink>,
    /// UTC milliseconds.
    pub expires_at: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PairLink {
    pub url: String,
    pub qr: QrView,
}

/// Answers `409 Conflict` with why and how to rebind, as `caudra serve pair`
/// prints, when no other device reaches the server, and mints no code then.
pub(crate) async fn invite(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if state.pair_addresses.is_empty() {
        return (
            StatusCode::CONFLICT,
            format!("{}\n", no_pair_line(state.listens_beyond_loopback)),
        )
            .into_response();
    }
    let minted = state
        .auth
        .mint_login_code(Instant::now())
        .map_err(|error| error.to_string())
        .and_then(|code| {
            code.pair_urls(&state.pair_addresses)
                .into_iter()
                .map(|url| {
                    let qr = qr::view(&url).map_err(|error| error.to_string())?;
                    Ok(PairLink { url, qr })
                })
                .collect::<Result<Vec<_>, String>>()
        });
    match minted {
        Ok(links) => {
            tracing::info!(
                ?principal,
                links = links.len(),
                "minted a sign-in code for another device"
            );
            Json(DevicePairing {
                links,
                expires_at: now_ms() + duration_ms(LOGIN_CODE_LIFETIME),
            })
            .into_response()
        }
        Err(error) => {
            tracing::error!(%error, "could not mint a sign-in code for another device");
            (StatusCode::INTERNAL_SERVER_ERROR, NO_CODE).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use http::Method;
    use test_case::test_case;

    use super::*;
    use crate::auth::{LOGIN_FRAGMENT, reachable_addresses};
    use crate::instance::ServerUrl;
    use crate::test_server::{Reply, TestServer};
    use crate::{LOOPBACK_ONLY, NO_REACHABLE_ADDRESS, REBIND_ADVICE};

    fn invite(server: &TestServer, token: &str) -> Reply {
        server.send(Method::POST, DEVICE_INVITATIONS_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    /// A wildcard on a host with no address another device reaches answers
    /// as a loopback bind does, with its own reason.
    #[test_case(Ipv4Addr::LOCALHOST.into(), LOOPBACK_ONLY ; "loopback_bind")]
    #[test_case(Ipv4Addr::UNSPECIFIED.into(), NO_REACHABLE_ADDRESS ; "wildcard_bind")]
    fn invitation_signs_in_one_device_once_from_each_reachable_address(ip: IpAddr, why: &str) {
        let server = TestServer::start_bound(ip);
        let token = server.device_token();

        let reply = invite(&server, &token);

        let addresses = reachable_addresses(ip, false);
        if addresses.is_empty() {
            assert_eq!(reply.status, StatusCode::CONFLICT);
            assert_eq!(reply.body, format!("{why} {REBIND_ADVICE}\n"));
            return;
        }
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let pairing: DevicePairing = serde_json::from_str(&reply.body).unwrap();
        let (_, code) = pairing.links[0].url.split_once(LOGIN_FRAGMENT).unwrap();
        let port = server.server.url().addr().port();
        let expected: Vec<String> = addresses
            .into_iter()
            .map(|ip| {
                format!(
                    "{}{LOGIN_FRAGMENT}{code}",
                    ServerUrl::from(SocketAddr::new(ip, port))
                )
            })
            .collect();
        let urls: Vec<&String> = pairing.links.iter().map(|link| &link.url).collect();
        assert_eq!(urls, expected.iter().collect::<Vec<_>>());
        for link in &pairing.links {
            assert_eq!(link.qr, qr::view(&link.url).unwrap());
        }
        assert_eq!(server.redeem(code).status, StatusCode::OK);
        assert_eq!(server.redeem(code).status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn invitation_needs_a_signed_in_browser() {
        let server = TestServer::start_bound(Ipv4Addr::UNSPECIFIED.into());

        let reply = server.send(Method::POST, DEVICE_INVITATIONS_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
}
