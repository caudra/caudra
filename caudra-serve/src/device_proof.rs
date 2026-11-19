//! What lets the app tell its paired server from another host at the same
//! address before it sends its device token. The server keeps one key in its
//! state directory and derives from it its own id and each device's pairing
//! key. A device learns both when it signs in, then asks an address to prove
//! it holds the key before the token goes there: an HMAC over a fresh nonce,
//! the server's id, and the origin the request names.
//!
//! The server proves only for an origin the connection itself vouches for:
//! an IP address and port this machine took the connection on, loopback or
//! `localhost` on a connection to loopback, the `caudra connect` name on a
//! connection the relay carried, or a name or address `[serve] allowed_hosts`
//! or `allowed_origins` lists, which is trusted as configured. A host that
//! forwards a challenge reaches this server at another address than the one
//! the app asked, so it gets no proof for its own, even where private
//! addresses repeat across networks.
//!
//! A router that forwards a public port to this machine's private address
//! hands each connection over at that private address. Anyone who reaches
//! the public port then gets proofs for the private address, so a host at
//! the same private address on another network can relay a phone's
//! challenge there and pass as this server. A configured address or origin
//! is vouched for on any connection, with the same reach.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
#[cfg(unix)]
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
#[cfg(not(unix))]
use caudra_storage::{StorageError, atomic_write_permissions};
use hmac::{Hmac, KeyInit, Mac};
use http::header::ORIGIN;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use url::{Host, Url};

use crate::acp_socket::single;
use crate::auth::{LOCALHOST, Principal};
use crate::devices::DeviceId;
use crate::routes::AppState;
use crate::{Ingress, Local};

pub(crate) const CHALLENGE_PATH: &str = "/api/devices/challenge";
pub(crate) const PAIRING_PATH: &str = "/api/devices/self/pairing";
const KEY_FILE: &str = "pairing.key";
#[cfg(not(unix))]
const KEY_MODE: u32 = 0o600;
const KEY_BYTES: usize = 32;
pub(crate) const NONCE_BYTES: usize = 32;
const SERVER_ID_BYTES: usize = 16;
const SERVER_ID_PURPOSE: &[u8] = b"caudra server id";
const DEVICE_KEY_PURPOSE: &[u8] = b"caudra device key";
const PROOF_PURPOSE: &[u8] = b"caudra pairing proof v1";
/// Ends each field of a derivation or proof. No id or origin holds it, and
/// the nonce, of fixed length, comes last.
const FIELD_END: u8 = 0;
const ANY_KEY: &str = "HMAC takes a key of any length";
const HTTPS: &str = "https";
pub(crate) const NOT_A_CHALLENGE: &str =
    "Send a JSON object with a device id and a 32-byte base64url nonce, from a page's origin\n";
/// The reason a phone that asks for a pairing gets from a server without
/// its pairing key, which the app reads.
pub(crate) const PAIRING_UNAVAILABLE: &str = "pairing_unavailable";
/// What a server without its pairing key says, before the error and the
/// remedy.
const PAIRING_OFF: &str =
    "Phones cannot pair with this server or check it. It could not open its pairing key:";
const RESTART_TO_PAIR: &str = "Fix that, then restart the server with caudra serve --replace.";
pub(crate) const ONLY_DEVICES: &str = "Only a signed-in device has a pairing\n";
/// The reason a challenge from an origin the connection does not vouch for
/// gets, which the app reads.
pub(crate) const UNVOUCHED_ORIGIN: &str = "unvouched_origin";
const UNVOUCHED_MESSAGE: &str = "This server proves only the address it took the connection on, loopback, its caudra connect address through the relay, or an origin [serve] allowed_origins or allowed_hosts lists. Behind a port forward, add the address the phone uses to [serve] allowed_origins";

type Digest = [u8; KEY_BYTES];

#[derive(Debug, thiserror::Error)]
pub(crate) enum PairingKeyError {
    #[cfg(unix)]
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[cfg(not(unix))]
    #[error(transparent)]
    File(#[from] StorageError),
    #[error("no secure random source: {0}")]
    Random(getrandom::Error),
    #[error(
        "{} is not a pairing key this version of Caudra writes; move it away to make a new one, then pair each phone again",
        .0.display()
    )]
    Unreadable(PathBuf),
}

/// Why a server pairs no phone. It opens its key once, as it starts, so
/// this lasts until it restarts.
#[derive(Debug, thiserror::Error)]
#[error("{} {}. {}", PAIRING_OFF, .0, RESTART_TO_PAIR)]
pub(crate) struct PairingUnavailable(#[from] PairingKeyError);

/// The 503 a request that needs the pairing key gets, with `message` saying
/// why the server has none.
pub(crate) fn refuse_pairing(message: String) -> Response {
    let refusal = Refusal {
        reason: PAIRING_UNAVAILABLE.to_owned(),
        message,
    };
    (StatusCode::SERVICE_UNAVAILABLE, Json(refusal)).into_response()
}

/// Whether [`PairingKey::open`] found the key or made it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KeyAge {
    Kept,
    New,
}

/// The server's one pairing key, which outlives restarts and the secret in
/// `serve.json`.
pub(crate) struct PairingKey(Digest);

/// What a signed-in device keeps to check its server later. Only `key` is
/// secret.
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub(crate) struct Pairing {
    pub server: String,
    pub device: String,
    pub key: String,
}

#[derive(Deserialize)]
struct Challenge {
    device: String,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Proof {
    pub proof: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Refusal {
    pub reason: String,
    pub message: String,
}

/// What the host in an origin is to this server.
enum Named {
    /// Its `caudra connect` address.
    Connect,
    Localhost,
    /// A name or address `[serve] allowed_hosts` lists, or an origin
    /// `allowed_origins` lists.
    Configured,
    Unknown,
}

impl PairingKey {
    /// The key in `directory`, made there when missing. A key file that holds
    /// anything else is left alone, since replacing it would make every
    /// paired app take this server for another. Reads and may write a file,
    /// so call it off the async runtime.
    pub(crate) fn open(directory: &Path) -> Result<(Self, KeyAge), PairingKeyError> {
        let path = directory.join(KEY_FILE);
        let (data, age) = load_or_make(&path)?;
        let key =
            Digest::try_from(data.as_slice()).map_err(|_| PairingKeyError::Unreadable(path))?;
        Ok((Self(key), age))
    }

    /// Names this server across restarts and addresses, without saying
    /// anything of its key.
    pub(crate) fn server_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(&mac(&self.0, &[SERVER_ID_PURPOSE])[..SERVER_ID_BYTES])
    }

    pub(crate) fn pairing(&self, device: &DeviceId) -> Pairing {
        Pairing {
            server: self.server_id(),
            device: device.to_string(),
            key: URL_SAFE_NO_PAD.encode(self.device_key(device)),
        }
    }

    /// The same for any device id, signed in or not, so a proof says nothing
    /// of which devices exist to anyone without a device's key.
    fn device_key(&self, device: &DeviceId) -> Digest {
        mac(
            &self.0,
            &[DEVICE_KEY_PURPOSE, device.to_string().as_bytes()],
        )
    }

    pub(crate) fn proof(&self, device: &DeviceId, origin: &str, nonce: &[u8]) -> Digest {
        let server = self.server_id();
        mac(
            &self.device_key(device),
            &[PROOF_PURPOSE, server.as_bytes(), origin.as_bytes(), nonce],
        )
    }
}

fn random_key() -> Result<Digest, PairingKeyError> {
    let mut key = Digest::default();
    getrandom::fill(&mut key).map_err(PairingKeyError::Random)?;
    Ok(key)
}

/// The owner-only file at `path`, which refuses a link or another owner's
/// file, written with a fresh key when it is missing.
#[cfg(unix)]
fn load_or_make(path: &Path) -> Result<(Vec<u8>, KeyAge), PairingKeyError> {
    let file = PrivateFile::new(path.to_owned(), KEY_BYTES)?;
    loop {
        let snapshot = file.load().map_err(|error| match error {
            PrivateFileError::TooLarge => PairingKeyError::Unreadable(path.to_owned()),
            error => error.into(),
        })?;
        if let Some(data) = snapshot.data {
            return Ok((data, KeyAge::Kept));
        }
        let key = random_key()?;
        match file.compare_exchange(&snapshot.revision, Some(&key)) {
            Ok(_) => {
                tracing::info!(path = %path.display(), "made the device pairing key");
                return Ok((key.to_vec(), KeyAge::New));
            }
            Err(PrivateFileError::Conflict) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

/// The file at `path` in the state directory, which only its owner reads,
/// written as `devices.json` is when it is missing. The serve lock keeps a
/// second server from writing it meanwhile.
#[cfg(not(unix))]
fn load_or_make(path: &Path) -> Result<(Vec<u8>, KeyAge), PairingKeyError> {
    match std::fs::read(path) {
        Ok(data) => return Ok((data, KeyAge::Kept)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(StorageError::from(error).into()),
    }
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(StorageError::from)?;
    }
    let key = random_key()?;
    atomic_write_permissions(path, &key, KEY_MODE)?;
    tracing::info!(path = %path.display(), "made the device pairing key");
    Ok((key.to_vec(), KeyAge::New))
}

fn mac(key: &[u8], fields: &[&[u8]]) -> Digest {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect(ANY_KEY);
    for field in fields {
        mac.update(field);
        mac.update(&[FIELD_END]);
    }
    mac.finalize().into_bytes().into()
}

fn nonce(text: &str) -> Option<[u8; NONCE_BYTES]> {
    URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

/// Whether the connection a challenge came on vouches for `origin`. An IP
/// address passes at the address and port this machine took the connection
/// on, a loopback address or `localhost` only on a connection to loopback,
/// the `caudra connect` name only through the relay over HTTPS, and any
/// other host only as configured.
fn vouches(
    origin: &str,
    ingress: Ingress,
    local: Option<SocketAddr>,
    named: impl Fn(&Host<&str>) -> Named,
) -> bool {
    let Ok(url) = Url::parse(origin) else {
        return false;
    };
    let (Some(host), Some(port)) = (url.host(), url.port_or_known_default()) else {
        return false;
    };
    let on_loopback = local.is_some_and(|local| local.ip().is_loopback());
    let reached_at = |ip: IpAddr| {
        (ip.is_loopback() && on_loopback)
            || local.is_some_and(|local| {
                local.ip().to_canonical() == ip.to_canonical() && local.port() == port
            })
    };
    match (ingress, named(&host), host) {
        (Ingress::Connect, Named::Connect, Host::Domain(_)) => {
            url.scheme() == HTTPS && url.port().is_none()
        }
        (Ingress::Connect, _, _) => false,
        (Ingress::Direct, Named::Configured, _) => true,
        (Ingress::Direct, Named::Localhost, _) => on_loopback,
        (Ingress::Direct, Named::Connect | Named::Unknown, Host::Domain(_)) => false,
        (Ingress::Direct, _, Host::Ipv4(ip)) => reached_at(ip.into()),
        (Ingress::Direct, _, Host::Ipv6(ip)) => reached_at(ip.into()),
    }
}

/// What `host` is to the server `state` describes, for a challenge that
/// names `origin`.
fn named(state: &AppState, origin: &str, host: &Host<&str>) -> Named {
    match host {
        Host::Domain(name) if state.connect.admits_host(name) => Named::Connect,
        Host::Domain(name) if name.eq_ignore_ascii_case(LOCALHOST) => Named::Localhost,
        _ if state
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin) =>
        {
            Named::Configured
        }
        Host::Domain(name) if state.hosts.configures_name(name) => Named::Configured,
        Host::Ipv4(ip) if state.hosts.configures_address((*ip).into()) => Named::Configured,
        Host::Ipv6(ip) if state.hosts.configures_address((*ip).into()) => Named::Configured,
        _ => Named::Unknown,
    }
}

/// Answers a device's challenge without a credential: any well-formed
/// device id gets the proof its key makes, so the answer tells a stranger
/// nothing, and a device signed out since still learns from its server's
/// next 401 that it is. An origin the connection does not vouch for gets
/// a 403 with [`UNVOUCHED_ORIGIN`].
pub(crate) async fn challenge(
    State(state): State<Arc<AppState>>,
    Extension(ingress): Extension<Ingress>,
    Extension(Local(local)): Extension<Local>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let key = match &state.pairing {
        Ok(key) => key,
        Err(unavailable) => return refuse_pairing(unavailable.to_string()),
    };
    let parsed = serde_json::from_slice::<Challenge>(&body)
        .ok()
        .and_then(|challenge| {
            Some((
                DeviceId::try_from(challenge.device).ok()?,
                nonce(&challenge.nonce)?,
                single(&headers, ORIGIN)?,
            ))
        });
    let Some((device, nonce, origin)) = parsed else {
        return (StatusCode::BAD_REQUEST, NOT_A_CHALLENGE).into_response();
    };
    if !vouches(origin, ingress, local, |host| named(&state, origin, host)) {
        tracing::debug!(
            ?ingress,
            ?local,
            "refused a challenge for an origin its connection does not vouch for"
        );
        let refusal = Refusal {
            reason: UNVOUCHED_ORIGIN.to_owned(),
            message: UNVOUCHED_MESSAGE.to_owned(),
        };
        return (StatusCode::FORBIDDEN, Json(refusal)).into_response();
    }
    let proof = URL_SAFE_NO_PAD.encode(key.proof(&device, origin, &nonce));
    Json(Proof { proof }).into_response()
}

/// The asking device's pairing, for an app that signed in before servers
/// handed it out with the token.
pub(crate) async fn pairing(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let key = match &state.pairing {
        Ok(key) => key,
        Err(unavailable) => return refuse_pairing(unavailable.to_string()),
    };
    match principal {
        Principal::Device(device) => Json(key.pairing(&device)).into_response(),
        Principal::Cli | Principal::Node(_) => {
            (StatusCode::NOT_FOUND, ONLY_DEVICES).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::SocketAddr;
    use std::path::PathBuf;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use http::header::{HOST, ORIGIN};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;
    use url::Host;

    use super::{
        CHALLENGE_PATH, Digest, KEY_BYTES, KEY_FILE, NONCE_BYTES, NOT_A_CHALLENGE, Named,
        ONLY_DEVICES, PAIRING_PATH, PAIRING_UNAVAILABLE, PROOF_PURPOSE, Pairing, PairingKey, Proof,
        Refusal, mac, nonce, vouches,
    };
    use crate::auth::{LOCALHOST, UNAUTHORIZED};
    use crate::devices::DeviceId;
    use crate::instance::SERVE_DIRECTORY;
    use crate::routes::{LOGIN_CODE_FIELD, LOGIN_PATH};
    use crate::test_server::{Reply, TestServer};
    use crate::{Access, Ingress};

    /// The vector the app's tests check their proof against.
    const VECTOR_KEY: Digest = [7; KEY_BYTES];
    const VECTOR_DEVICE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const VECTOR_SERVER: &str = "gYja-j5OURPp6xatEzXR4Q";
    const VECTOR_DEVICE_KEY: &str = "LaWmasF9pRmqPesYucuPqsdaDdHujKyWS43CiPTscb8";
    const VECTOR_ORIGIN: &str = "http://192.168.1.20:22837";
    const VECTOR_NONCE: [u8; NONCE_BYTES] = [9; NONCE_BYTES];
    const VECTOR_PROOF: &str = "VSnaIG1MzXN8nTFFzEk0vDE7jWrb5tXdF7Mpfd3f8Zk";
    const CONNECT_HOST: &str = "quiet-otter.d.caudra.net";
    const CONNECT_ORIGIN: &str = "https://quiet-otter.d.caudra.net";
    const PLAIN_CONNECT_ORIGIN: &str = "http://quiet-otter.d.caudra.net";
    const OTHER_PORT_CONNECT_ORIGIN: &str = "https://quiet-otter.d.caudra.net:8443";
    const CONFIGURED_HOST: &str = "caudra.example";
    const CONFIGURED_ORIGIN: &str = "https://caudra.example";
    const UNKNOWN_ORIGIN: &str = "https://elsewhere.example";
    const LAN_ORIGIN_OTHER_PORT: &str = "http://192.168.1.20:22838";
    const LAN_ORIGIN_DEFAULT_PORT: &str = "http://192.168.1.20";
    const IPV6_ORIGIN: &str = "http://[fd00::20]:22837";
    const FORWARDED_LOOPBACK_ORIGIN: &str = "http://127.0.0.1:9000";
    const LOCALHOST_ORIGIN: &str = "http://localhost:22837";
    const LINK_LOCAL_ORIGIN: &str = "http://[fe80::20]:22837";
    const SCOPED_ADDRESS: &str = "[fe80::20%2]:22837";
    const CONFIGURED_IP: &str = "203.0.113.7";
    const CONFIGURED_IP_ORIGIN: &str = "http://203.0.113.7:8080";
    const CONFIGURED_IP_HOST: &str = "203.0.113.7:8080";
    const LAN_ADDRESS: &str = "192.168.1.20:22837";
    const LAN_DEFAULT_PORT_ADDRESS: &str = "192.168.1.20:80";
    const OTHER_LAN_ADDRESS: &str = "10.0.0.5:22837";
    const IPV6_ADDRESS: &str = "[fd00::20]:22837";
    const LOOPBACK_ADDRESS: &str = "127.0.0.1:22837";
    const NONCE: &str = "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk";
    const SHORT_NONCE: &str = "CQkJ";
    const UNKNOWN_DEVICE: &str = "EBAQEBAQEBAQEBAQEBAQEA";
    const NOT_A_DEVICE: &str = "challenge";
    const NOT_JSON: &str = "{";
    const DEVICE_FIELD: &str = "device";
    const NONCE_FIELD: &str = "nonce";
    const TOKEN_FIELD: &str = "token";
    const PAIRING_FIELD: &str = "pairing";
    const PROOF_DIFFERS: &str = "the proof does not match the device's key";
    const SHORT_KEY: &[u8] = &[7; KEY_BYTES - 1];
    const LONG_KEY: &[u8] = &[7; KEY_BYTES + 1];

    enum Asking {
        Own,
        Other,
        Unknown,
        SignedOut,
    }

    enum Malformed {
        NotJson,
        ShortNonce,
        NotADevice,
        NoOrigin,
    }

    /// Where an app learned its pairing.
    enum Learned {
        AtSignIn,
        FromTheRoute,
    }

    /// What keeps a server from its pairing key.
    enum Unreadable {
        ShortKey,
        LongKey,
        #[cfg(unix)]
        SharedState,
    }

    enum Credential {
        Secret,
        Nothing,
    }

    /// Whom a challenge names as its origin.
    enum Asked {
        OwnAddress,
        ConfiguredName,
        ConfiguredOrigin,
        ConfiguredHost,
    }

    fn pairing_of(server: &TestServer, token: &str) -> Reply {
        server.send(Method::GET, PAIRING_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn paired(server: &TestServer, token: &str) -> Pairing {
        serde_json::from_str(&pairing_of(server, token).body).unwrap()
    }

    fn sign_in(server: &TestServer, asks_for_pairing: bool) -> Reply {
        server.send(Method::POST, LOGIN_PATH, |request| {
            request.json(&json!({
                LOGIN_CODE_FIELD: server.login_code(),
                PAIRING_FIELD: asks_for_pairing,
            }))
        })
    }

    /// A fresh sign-in's token and the pairing that came with it.
    fn signed_in(server: &TestServer) -> (String, Pairing) {
        let reply = sign_in(server, true);
        let mut body: Value = serde_json::from_str(&reply.body).unwrap();
        let pairing = serde_json::from_value(body[PAIRING_FIELD].take()).unwrap();
        (body[TOKEN_FIELD].as_str().unwrap().to_owned(), pairing)
    }

    fn challenge(server: &TestServer, device: &str, nonce: &str) -> Reply {
        challenge_from(server, &server.origin(), device, nonce)
    }

    fn challenge_from(server: &TestServer, origin: &str, device: &str, nonce: &str) -> Reply {
        server.send(Method::POST, CHALLENGE_PATH, |request| {
            request
                .header(ORIGIN, origin)
                .json(&json!({ DEVICE_FIELD: device, NONCE_FIELD: nonce }))
        })
    }

    /// Checks `reply` as the app does, with what it kept of its pairing.
    fn proves(pairing: &Pairing, origin: &str, reply: &Reply) -> bool {
        let Proof { proof } = serde_json::from_str(&reply.body).unwrap();
        let key = URL_SAFE_NO_PAD.decode(&pairing.key).unwrap();
        let expected = mac(
            &key,
            &[
                PROOF_PURPOSE,
                pairing.server.as_bytes(),
                origin.as_bytes(),
                &nonce(NONCE).unwrap(),
            ],
        );
        URL_SAFE_NO_PAD.encode(expected) == proof
    }

    fn named(host: &Host<&str>) -> Named {
        match host {
            Host::Domain(name) if *name == CONNECT_HOST => Named::Connect,
            Host::Domain(name) if *name == LOCALHOST => Named::Localhost,
            Host::Domain(name) if *name == CONFIGURED_HOST => Named::Configured,
            Host::Ipv4(ip) if ip.to_string() == CONFIGURED_IP => Named::Configured,
            _ => Named::Unknown,
        }
    }

    #[test_case(VECTOR_ORIGIN, VECTOR_PROOF ; "lan_origin")]
    fn proof_matches_the_vector_the_app_checks(origin: &str, expected: &str) {
        let key = PairingKey(VECTOR_KEY);
        let device = DeviceId::try_from(VECTOR_DEVICE.to_owned()).unwrap();

        let pairing = key.pairing(&device);
        let proof = key.proof(&device, origin, &VECTOR_NONCE);

        assert_eq!(pairing.server, VECTOR_SERVER);
        assert_eq!(pairing.key, VECTOR_DEVICE_KEY);
        assert_eq!(URL_SAFE_NO_PAD.encode(proof), expected);
    }

    #[test_case(CONNECT_ORIGIN ; "connect_origin")]
    #[test_case(LAN_ORIGIN_OTHER_PORT ; "another_port")]
    fn proof_for_one_origin_never_proves_another(other: &str) {
        let key = PairingKey(VECTOR_KEY);
        let device = DeviceId::try_from(VECTOR_DEVICE.to_owned()).unwrap();

        assert_ne!(
            key.proof(&device, VECTOR_ORIGIN, &VECTOR_NONCE),
            key.proof(&device, other, &VECTOR_NONCE)
        );
    }

    #[test_case(VECTOR_ORIGIN, Ingress::Direct, Some(LAN_ADDRESS), true ; "lan_address_taken_there")]
    #[test_case(VECTOR_ORIGIN, Ingress::Direct, Some(OTHER_LAN_ADDRESS), false ; "forwarded_from_another_address")]
    #[test_case(LAN_ORIGIN_OTHER_PORT, Ingress::Direct, Some(LAN_ADDRESS), false ; "another_port")]
    #[test_case(LAN_ORIGIN_DEFAULT_PORT, Ingress::Direct, Some(LAN_DEFAULT_PORT_ADDRESS), true ; "default_port")]
    #[test_case(IPV6_ORIGIN, Ingress::Direct, Some(IPV6_ADDRESS), true ; "ipv6_address_taken_there")]
    #[test_case(LINK_LOCAL_ORIGIN, Ingress::Direct, Some(SCOPED_ADDRESS), true ; "ipv6_address_with_a_scope")]
    #[test_case(FORWARDED_LOOPBACK_ORIGIN, Ingress::Direct, Some(LOOPBACK_ADDRESS), true ; "loopback_on_another_port")]
    #[test_case(FORWARDED_LOOPBACK_ORIGIN, Ingress::Direct, Some(LAN_ADDRESS), false ; "loopback_at_a_lan_address")]
    #[test_case(LOCALHOST_ORIGIN, Ingress::Direct, Some(LOOPBACK_ADDRESS), true ; "localhost_on_loopback")]
    #[test_case(LOCALHOST_ORIGIN, Ingress::Direct, Some(LAN_ADDRESS), false ; "localhost_at_a_lan_address")]
    #[test_case(LOCALHOST_ORIGIN, Ingress::Connect, None, false ; "localhost_through_the_relay")]
    #[test_case(CONFIGURED_IP_ORIGIN, Ingress::Direct, Some(OTHER_LAN_ADDRESS), true ; "configured_address_behind_a_port_forward")]
    #[test_case(CONFIGURED_IP_ORIGIN, Ingress::Connect, None, false ; "configured_address_through_the_relay")]
    #[test_case(VECTOR_ORIGIN, Ingress::Direct, None, false ; "control_socket")]
    #[test_case(VECTOR_ORIGIN, Ingress::Connect, None, false ; "ip_address_through_the_relay")]
    #[test_case(CONNECT_ORIGIN, Ingress::Connect, None, true ; "connect_name_through_the_relay")]
    #[test_case(PLAIN_CONNECT_ORIGIN, Ingress::Connect, None, false ; "plain_connect_name_through_the_relay")]
    #[test_case(OTHER_PORT_CONNECT_ORIGIN, Ingress::Connect, None, false ; "connect_name_on_another_port")]
    #[test_case(CONNECT_ORIGIN, Ingress::Direct, Some(LAN_ADDRESS), false ; "connect_name_at_a_listener")]
    #[test_case(CONFIGURED_ORIGIN, Ingress::Direct, Some(LAN_ADDRESS), true ; "configured_name_at_a_listener")]
    #[test_case(CONFIGURED_ORIGIN, Ingress::Connect, None, false ; "configured_name_through_the_relay")]
    #[test_case(UNKNOWN_ORIGIN, Ingress::Direct, Some(LAN_ADDRESS), false ; "unknown_name")]
    fn connection_vouches_only_for_its_own_origin(
        origin: &str,
        ingress: Ingress,
        local: Option<&str>,
        vouched: bool,
    ) {
        let local = local.map(|local| local.parse::<SocketAddr>().unwrap());

        assert_eq!(vouches(origin, ingress, local, named), vouched);
    }

    #[test_case(Asking::Own, true ; "right_secret")]
    #[test_case(Asking::Other, false ; "wrong_device")]
    #[test_case(Asking::Unknown, false ; "unknown_device")]
    #[test_case(Asking::SignedOut, true ; "revoked_device")]
    fn challenge_proves_only_the_asking_devices_key(asking: Asking, proved: bool) {
        let server = TestServer::start();
        let (token, pairing) = signed_in(&server);
        let (_, other) = signed_in(&server);
        let device = match asking {
            Asking::Own => pairing.device.clone(),
            Asking::Other => other.device,
            Asking::Unknown => UNKNOWN_DEVICE.to_owned(),
            Asking::SignedOut => {
                server.sign_out(&pairing.device);
                assert_eq!(pairing_of(&server, &token).status, StatusCode::UNAUTHORIZED);
                pairing.device.clone()
            }
        };

        let reply = challenge(&server, &device, NONCE);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            proves(&pairing, &server.origin(), &reply),
            proved,
            "{PROOF_DIFFERS}"
        );
    }

    /// A forwarded origin's refusal needs a listener beyond loopback, so
    /// `connection_vouches_only_for_its_own_origin` and the relay's tests
    /// check it.
    #[test_case(Asked::OwnAddress ; "own_address")]
    #[test_case(Asked::ConfiguredName ; "allowed_hostname")]
    #[test_case(Asked::ConfiguredOrigin ; "allowed_origin_behind_a_port_forward")]
    #[test_case(Asked::ConfiguredHost ; "allowed_host_address_behind_a_port_forward")]
    fn challenge_proves_what_the_connection_vouches_for(asked: Asked) {
        let server = TestServer::start_with_access(Access {
            allowed_origins: vec![VECTOR_ORIGIN.to_owned(), CONFIGURED_ORIGIN.to_owned()],
            allowed_hosts: vec![Host::parse(CONFIGURED_IP).unwrap()],
            ..Access::default()
        });
        let (_, pairing) = signed_in(&server);
        let (origin, host) = match asked {
            Asked::OwnAddress => (server.origin(), None),
            Asked::ConfiguredName => (CONFIGURED_ORIGIN.to_owned(), None),
            Asked::ConfiguredOrigin => (VECTOR_ORIGIN.to_owned(), None),
            Asked::ConfiguredHost => (CONFIGURED_IP_ORIGIN.to_owned(), Some(CONFIGURED_IP_HOST)),
        };

        let reply = server.send(Method::POST, CHALLENGE_PATH, |request| {
            let request = request
                .header(ORIGIN, &origin)
                .json(&json!({ DEVICE_FIELD: pairing.device, NONCE_FIELD: NONCE }));
            match host {
                Some(host) => request.header(HOST, host),
                None => request,
            }
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(proves(&pairing, &origin, &reply), "{PROOF_DIFFERS}");
    }

    #[test_case(Malformed::NotJson ; "not_json")]
    #[test_case(Malformed::ShortNonce ; "short_nonce")]
    #[test_case(Malformed::NotADevice ; "not_a_device_id")]
    #[test_case(Malformed::NoOrigin ; "no_origin")]
    fn malformed_challenge_is_refused(malformed: Malformed) {
        let server = TestServer::start();
        let (_, pairing) = signed_in(&server);
        let device = pairing.device;
        let secret = server.server.secret().expose().to_owned();

        let reply = match malformed {
            Malformed::NotJson => server.send(Method::POST, CHALLENGE_PATH, |request| {
                request.body(NOT_JSON)
            }),
            Malformed::ShortNonce => challenge(&server, &device, SHORT_NONCE),
            Malformed::NotADevice => challenge(&server, NOT_A_DEVICE, NONCE),
            Malformed::NoOrigin => {
                server.send_without_origin(Method::POST, CHALLENGE_PATH, |request| {
                    request
                        .bearer_auth(secret)
                        .json(&json!({ DEVICE_FIELD: device, NONCE_FIELD: NONCE }))
                })
            }
        };

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, NOT_A_CHALLENGE);
    }

    #[test_case(Learned::AtSignIn ; "at_sign_in")]
    #[test_case(Learned::FromTheRoute ; "from_the_pairing_route")]
    fn pairing_outlives_a_restart(learned: Learned) {
        let server = TestServer::start();
        let (token, at_sign_in) = signed_in(&server);
        let before = match learned {
            Learned::AtSignIn => at_sign_in,
            Learned::FromTheRoute => paired(&server, &token),
        };

        let server = server.restart();

        assert_eq!(paired(&server, &token), before);
        assert!(proves(
            &before,
            &server.origin(),
            &challenge(&server, &before.device, NONCE)
        ));
    }

    /// A server that could not read its pairing key, and the path the
    /// reason it gives names.
    fn without_a_key(unreadable: Unreadable) -> (TestServer, PathBuf) {
        let stored = match unreadable {
            Unreadable::ShortKey => SHORT_KEY,
            Unreadable::LongKey => LONG_KEY,
            #[cfg(unix)]
            Unreadable::SharedState => {
                let server = TestServer::start_claimed_in_group_writable();
                let shared = server
                    .state_dir
                    .persistent_path()
                    .parent()
                    .unwrap()
                    .to_owned();
                return (server, shared);
            }
        };
        let server = TestServer::start();
        let path = server
            .state_dir
            .persistent_path()
            .join(SERVE_DIRECTORY)
            .join(KEY_FILE);
        fs::write(&path, stored).unwrap();
        (server.restart(), path)
    }

    #[test_case(Unreadable::ShortKey ; "key_too_short")]
    #[test_case(Unreadable::LongKey ; "key_too_long")]
    #[cfg_attr(unix, test_case(Unreadable::SharedState ; "state_its_group_may_write"))]
    fn pairing_is_refused_without_a_pairing_key(unreadable: Unreadable) {
        let (server, named) = without_a_key(unreadable);

        let replies = [
            sign_in(&server, true),
            challenge(&server, UNKNOWN_DEVICE, NONCE),
        ];

        for reply in replies {
            assert_eq!(
                reply.status,
                StatusCode::SERVICE_UNAVAILABLE,
                "{}",
                reply.body
            );
            let refusal: Refusal = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(refusal.reason, PAIRING_UNAVAILABLE);
            assert!(
                refusal.message.contains(&named.display().to_string()),
                "{}",
                refusal.message
            );
        }
    }

    #[test_case(Unreadable::LongKey ; "key_too_long")]
    #[cfg_attr(unix, test_case(Unreadable::SharedState ; "state_its_group_may_write"))]
    fn browser_signs_in_without_a_pairing_key(unreadable: Unreadable) {
        let (server, _) = without_a_key(unreadable);

        let reply = sign_in(&server, false);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert!(body[TOKEN_FIELD].is_string());
        assert!(body.get(PAIRING_FIELD).is_none());
    }

    #[test_case(Credential::Secret, StatusCode::NOT_FOUND, ONLY_DEVICES ; "command_line_secret")]
    #[test_case(Credential::Nothing, StatusCode::UNAUTHORIZED, UNAUTHORIZED ; "no_credential")]
    fn only_a_device_has_a_pairing(credential: Credential, status: StatusCode, body: &str) {
        let server = TestServer::start();
        let secret = server.server.secret().expose().to_owned();

        let reply = match credential {
            Credential::Secret => pairing_of(&server, &secret),
            Credential::Nothing => server.send(Method::GET, PAIRING_PATH, |request| request),
        };

        assert_eq!(reply.status, status);
        assert_eq!(reply.body, body);
    }
}
