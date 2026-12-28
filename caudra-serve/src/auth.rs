use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_config::limits::Refusal;
use caudra_config::spaces::{CallerSpace, SpaceContext};
use caudra_connect::label::redact;
use caudra_link::Acting;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
#[cfg(caudra_computers)]
use caudra_storage::sessions::{holds_session_lease, process_started};
use caudra_storage::spaces::is_divided;
use hmac::{Hmac, KeyInit, Mac};
use http::header::{AUTHORIZATION, HOST, ORIGIN, UPGRADE, WWW_AUTHENTICATE};
use http::uri::Authority;
use http::{HeaderMap, Method, StatusCode, Uri};
use jiff::Timestamp;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Host;

use crate::acp_socket::single;
use crate::connect::{CONNECT_INTERFACE, ConnectLink, HTTPS_SCHEME};
use crate::device_proof::refuse_pairing;
use crate::devices::{DeviceId, Devices, UnsavedSignOut};
use crate::instance::{HTTP_SCHEME, ServerUrl};
use crate::interfaces::{PairChoice, PairInterface};
use crate::link::{SESSION_HEADER, spawn_blocking};
use crate::node::{Caller, HUB_OWN_READS};
use crate::route::Route;
use crate::routes::AppState;
#[cfg(caudra_computers)]
use crate::{ControlPeer, PeerProcess};
use crate::{Ingress, Peer, ServeError};

pub(crate) const UNAUTHORIZED: &str = "Unauthorized: open the link `caudra serve` or `caudra serve pair` prints, or send the secret in serve.json as a bearer token\n";
const LOGIN_REFUSED: &str = "This sign-in link was used already or has expired. Run `caudra serve`, or `caudra serve pair` for another device, for a fresh one.\n";
const CLI_ONLY: &str = "Only the command line may do this, with the secret in serve.json\n";
pub(crate) const TOO_MANY_SIGN_INS: &str =
    "Too many sign-ins through caudra connect. Wait a minute, then open the link again.\n";
pub(crate) const UNKNOWN_HOST: &str = "This server answers only to localhost, to its own addresses, and to the names [serve] allowed_hosts lists\n";
pub(crate) const FOREIGN_ORIGIN: &str =
    "Only a page this server served, or one [serve] allowed_origins lists, may do this\n";
const NO_RANDOM: &str = "No secure random source\n";
pub(crate) const DEVICE_NOT_SAVED: &str = "This browser is not signed in: the server could not save its device list, so the sign-in would not survive a restart. See the server's log, then open a fresh link from `caudra serve pair`.\n";
const NOT_A_LOGIN_CODE: &str = "not a login code this version of Caudra mints";
const NOT_A_SECRET: &str = "not a server secret this version of Caudra writes";
const NOT_A_PAIRING_ID: &str = "not a pairing id this version of Caudra mints";
/// How long a settled pairing stays readable, so a watcher that asks again
/// once its wait ran out still learns how it ended.
const SETTLED_KEPT: Duration = Duration::from_secs(60);
const TOKEN_BYTES: usize = 32;
pub(crate) const SHA256_BYTES: usize = 32;
const BEARER_SCHEME: &str = "Bearer";
/// RFC 6750 allows more, but every client sends one space, and a request
/// that sends another form gets the same 401 as a wrong token.
const BEARER_SEPARATOR: char = ' ';
/// The name of this machine's loopback address. The Host check admits it on
/// any port and on the socket.
pub const LOCALHOST: &str = "localhost";
/// What precedes the login code in the URL a person opens.
pub const LOGIN_FRAGMENT: &str = "/#code=";
pub const LOGIN_CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// A page asks for a ticket right before it opens its socket.
pub(crate) const TICKET_LIFETIME: Duration = Duration::from_secs(30);
/// A page asks for a node socket's ticket once what the socket opens is
/// ready, such as a terminal that started.
pub(crate) const SOCKET_TICKET_LIFETIME: Duration = Duration::from_secs(60);
/// A media element sends its ticket again with every seek, so it lasts long
/// enough to watch a recording through and short enough that a link that
/// leaked soon stops working. A page asks for another when one runs out.
pub(crate) const PLAYBACK_TICKET_LIFETIME: Duration = Duration::from_secs(10 * 60);
pub(crate) const FOREIGN_ORIGIN_REFUSED: &str = "refused a request from another origin";
const UNKNOWN_HOST_REFUSED: &str = "refused a request for a host the server does not know";
pub(crate) const NO_CREDENTIAL_REFUSED: &str = "refused a request without a credential";
#[cfg(caudra_computers)]
const SESSION_NOT_HELD: &str = "the caller does not hold the session it claims";
#[cfg(caudra_computers)]
const SESSION_NOT_READ: &str = "could not read who holds the session a caller claims";
#[cfg(caudra_computers)]
const SESSION_PEER_GONE: &str = "the process that connected has exited, and another now has its ID";
pub(crate) const CLI_ONLY_REFUSED: &str = "refused a browser a command-line route";
pub(crate) const HUB_OWN_WORK_REFUSED: &str =
    "refused a request the hub made for no one beyond reading its lists";
pub(crate) const HUB_OWN_WORK: &str =
    "Acting for no one, the hub may only read this machine's lists\n";
const PERSON_ONLY: &str = "Only a person may do this, not an agent\n";
const PERSON_ONLY_REFUSED: &str = "refused a session's agent a route of the user's";
pub(crate) const UNKNOWN_SPACE: &str = "This machine does not know the space of this session yet. It takes its spaces from the hub that manages it.";
/// How a node hears of the command line and of a device signed out since.
const COMMAND_LINE: &str = "command line";
const SIGNED_OUT_DEVICE: &str = "signed-out device";
const ANY_KEY: &str = "HMAC takes a key of any length";
/// Ends a seal's purpose, which never holds it, before what is sealed.
const PURPOSE_END: u8 = 0;

pub(crate) type Fingerprint = [u8; SHA256_BYTES];

/// What the command line sends as a bearer token, fresh for each server
/// start. It stays in `serve.json` and never reaches a browser.
#[derive(Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct Secret(String);

impl TryFrom<String> for Secret {
    type Error = &'static str;

    fn try_from(secret: String) -> Result<Self, Self::Error> {
        is_token(&secret)
            .then_some(Self(secret))
            .ok_or(NOT_A_SECRET)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl Secret {
    pub(crate) fn generate() -> Result<Self, ServeError> {
        random_token().map(Self)
    }

    #[cfg(test)]
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    pub(crate) fn bearer(&self) -> String {
        format!("{BEARER_SCHEME}{BEARER_SEPARATOR}{}", self.0)
    }

    /// Whether both came from the same server start.
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    fn admits(&self, presented: &str) -> bool {
        self.0.as_bytes().ct_eq(presented.as_bytes()).into()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

/// Signs one browser in, once, within five minutes of being minted. The
/// command line prints the one a server sends it, so it reads only what a
/// server mints: the encoding of a random token.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct LoginCode(String);

impl TryFrom<String> for LoginCode {
    type Error = &'static str;

    fn try_from(code: String) -> Result<Self, Self::Error> {
        is_token(&code)
            .then_some(Self(code))
            .ok_or(NOT_A_LOGIN_CODE)
    }
}

impl Serialize for LoginCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl LoginCode {
    /// The code rides in the fragment, which a browser never sends, so no
    /// request line or log carries it.
    pub(crate) fn login_url(&self, server: &ServerUrl) -> String {
        format!("{server}{LOGIN_FRAGMENT}{}", self.0)
    }

    pub(crate) fn connect_url(&self, connect: &ConnectLink) -> String {
        format!("{}{LOGIN_FRAGMENT}{}", connect.url(), self.0)
    }

    /// A link with this one code at each of `interfaces`, so whichever one
    /// device opens first spends them all, after the `connect` one while a
    /// browser trusts its certificate.
    pub(crate) fn pair_choices(
        &self,
        interfaces: &[PairInterface],
        connect: Option<&ConnectLink>,
    ) -> Vec<PairChoice> {
        let connect = connect
            .filter(|connect| connect.certified)
            .map(|connect| PairChoice {
                interface: CONNECT_INTERFACE.to_owned(),
                address: connect.address(),
                url: self.connect_url(connect),
            });
        connect
            .into_iter()
            .chain(interfaces.iter().map(|interface| PairChoice {
                interface: interface.interface.clone(),
                address: interface.address.to_string(),
                url: self.login_url(&ServerUrl::from(interface.address)),
            }))
            .collect()
    }
}

impl fmt::Debug for LoginCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LoginCode(..)")
    }
}

/// Names one login code to whoever may watch what becomes of it, never the
/// code itself, so no request line carries a code.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct PairingId(String);

impl TryFrom<String> for PairingId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        is_token(&id).then_some(Self(id)).ok_or(NOT_A_PAIRING_ID)
    }
}

impl Serialize for PairingId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl fmt::Display for PairingId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What became of a login code: still waiting, spent by the device that
/// signed in, run out, or spent by signing out every device.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingState {
    Pending,
    SignedIn { label: String, address: String },
    Expired,
    Cancelled,
}

/// A fresh login code and what names it to its watchers.
pub(crate) struct MintedCode {
    pub code: LoginCode,
    pub pairing: PairingId,
}

/// A browser signed in, and the code it spent.
pub(crate) struct Redeemed {
    pub token: DeviceToken,
    pub device: DeviceId,
    pub pairing: PairingId,
}

/// One login code's fate, kept for its minter to watch.
struct Pairing {
    minter: Option<DeviceId>,
    expires: Instant,
    state: PairingState,
}

impl Pairing {
    /// The command line watches every code, a browser only the ones it
    /// minted, and a linked process none.
    fn watched_by(&self, asker: &Principal) -> bool {
        match asker {
            Principal::Cli => true,
            Principal::Device(id) => self.minter.as_ref() == Some(id),
            Principal::Hub(_) => false,
        }
    }
}

/// What a signed-in browser sends as its bearer token instead of the secret.
#[derive(Serialize)]
#[serde(transparent)]
pub(crate) struct DeviceToken(String);

/// Authorizes scoped browser requests that cannot carry a bearer header.
#[derive(Serialize)]
#[serde(transparent)]
pub(crate) struct Ticket(String);

impl Ticket {
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Ticket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Ticket(..)")
    }
}

/// Random codes, each good for what it was minted for until it expires, kept
/// only as fingerprints. Most work once, and a playback ticket works again.
struct Codes<T = ()> {
    lifetime: Duration,
    expiries: HashMap<Fingerprint, (Instant, T)>,
}

impl<T> Codes<T> {
    fn new(lifetime: Duration) -> Self {
        Self {
            lifetime,
            expiries: HashMap::new(),
        }
    }

    fn mint(&mut self, now: Instant, minted_for: T) -> Result<String, ServeError> {
        self.expiries.retain(|_, (expiry, _)| now < *expiry);
        let code = random_token()?;
        self.expiries
            .insert(fingerprint(&code), (now + self.lifetime, minted_for));
        Ok(code)
    }

    /// Spends `code` whatever it was minted for, so a code offered for the
    /// wrong purpose works nowhere after, and hands back what it was minted
    /// for while it is fresh.
    fn redeem(&mut self, code: &str, now: Instant) -> Option<T> {
        self.expiries
            .remove(&fingerprint(code))
            .filter(|(expiry, _)| now < *expiry)
            .map(|(_, minted_for)| minted_for)
    }

    /// What a fresh `code` was minted for, leaving it good for the next
    /// request.
    fn admit(&self, code: &str, now: Instant) -> Option<&T> {
        self.expiries
            .get(&fingerprint(code))
            .filter(|(expiry, _)| now < *expiry)
            .map(|(_, minted_for)| minted_for)
    }

    fn clear(&mut self) {
        self.expiries.clear();
    }
}

/// The one socket to a node a hub ticket opens: its path under the hub, and
/// the process of the node the opening selects, if it selects one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SocketScope {
    pub path: String,
    pub instance: Option<String>,
}

/// The codes in flight, each kept with whoever a ticket opens a socket for.
struct SignIn {
    /// Each with the browser that minted it, `None` for the command line,
    /// and its pairing.
    login_codes: Codes<(Option<DeviceId>, PairingId)>,
    /// What became of each login code minted lately.
    pairings: HashMap<PairingId, Pairing>,
    tickets: Codes<Principal>,
    socket_tickets: Codes<(SocketScope, Principal)>,
    workbench_tickets: Codes<(String, Principal)>,
    playback_tickets: Codes<(String, Principal)>,
    /// How often every device was signed out, so a sign-in that spent its
    /// code before one finished signs nobody in.
    signed_out_all: u64,
}

impl SignIn {
    /// A login code for `minter`, with a pairing that tells what becomes
    /// of it. Pairings settled a while ago go.
    fn mint_login_code(
        &mut self,
        now: Instant,
        minter: Option<DeviceId>,
    ) -> Result<MintedCode, ServeError> {
        let pairing = PairingId(random_token()?);
        let code = self
            .login_codes
            .mint(now, (minter.clone(), pairing.clone()))?;
        self.pairings
            .retain(|_, kept| now < kept.expires + SETTLED_KEPT);
        self.pairings.insert(
            pairing.clone(),
            Pairing {
                minter,
                expires: now + LOGIN_CODE_LIFETIME,
                state: PairingState::Pending,
            },
        );
        Ok(MintedCode {
            code: LoginCode(code),
            pairing,
        })
    }

    /// Settles `pairing` as `state`, once.
    fn settle(&mut self, pairing: &PairingId, state: PairingState) {
        if let Some(pairing) = self.pairings.get_mut(pairing)
            && pairing.state == PairingState::Pending
        {
            pairing.state = state;
        }
    }
}

/// Who sent a request to `/api`. A browser may read and sign in another
/// browser, but only the command line may stop the server.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Principal {
    Cli,
    Device(DeviceId),
    /// The hub at the other end of an authenticated link. No bearer token
    /// names one, so it reaches only what comes over its link, never `/api`.
    Hub(HubCaller),
}

/// A hub calling a node: its node id, and whom it says it acts
/// for, `None` for its own work.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct HubCaller {
    pub hub: String,
    pub on_behalf_of: Option<Acting>,
}

impl Principal {
    /// Whom a request from `self` acts for, as a node sees it: the hub's
    /// own work names no one.
    pub(crate) fn acting(&self) -> Option<Acting> {
        match self {
            Self::Cli => Some(Acting::Cli),
            Self::Device(id) => Some(Acting::Device { id: id.to_string() }),
            Self::Hub(caller) => caller.on_behalf_of.clone(),
        }
    }
}

/// Who may call `/api`: the command line with the secret, or a browser with
/// the device token it got for a login code. No cookie is ever set, because a
/// browser sends the cookies of a host to every port on it.
pub(crate) struct Auth {
    secret: Secret,
    sign_in: Mutex<SignIn>,
    /// Held by a sign-in until its device is saved, and by signing every
    /// device out, so neither holds the codes while it writes the devices.
    signing: Mutex<()>,
    devices: Arc<Devices>,
    /// Told each time a pairing settles.
    pairings_settled: watch::Sender<()>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LoginRefusal {
    Unknown,
    NoRandom,
    NotSaved,
    TooMany,
    /// The device asked for a pairing, and the server has no pairing key to
    /// give it with its token, for the reason this names.
    PairingUnavailable(String),
}

impl IntoResponse for LoginRefusal {
    fn into_response(self) -> Response {
        match self {
            Self::PairingUnavailable(message) => return refuse_pairing(message),
            Self::Unknown => (StatusCode::UNAUTHORIZED, LOGIN_REFUSED),
            Self::TooMany => (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_SIGN_INS),
            Self::NoRandom => (StatusCode::INTERNAL_SERVER_ERROR, NO_RANDOM),
            Self::NotSaved => (StatusCode::INTERNAL_SERVER_ERROR, DEVICE_NOT_SAVED),
        }
        .into_response()
    }
}

impl Auth {
    pub(crate) fn new(secret: Secret, devices: Devices) -> Self {
        Self {
            secret,
            sign_in: Mutex::new(SignIn {
                login_codes: Codes::new(LOGIN_CODE_LIFETIME),
                pairings: HashMap::new(),
                tickets: Codes::new(TICKET_LIFETIME),
                socket_tickets: Codes::new(SOCKET_TICKET_LIFETIME),
                workbench_tickets: Codes::new(TICKET_LIFETIME),
                playback_tickets: Codes::new(PLAYBACK_TICKET_LIFETIME),
                signed_out_all: 0,
            }),
            signing: Mutex::new(()),
            devices: Arc::new(devices),
            pairings_settled: watch::Sender::new(()),
        }
    }

    pub(crate) fn secret(&self) -> &Secret {
        &self.secret
    }

    pub(crate) fn devices(&self) -> &Arc<Devices> {
        &self.devices
    }

    /// A login code for the command line, which only signing out every
    /// device spends.
    pub(crate) fn mint_login_code(&self, now: Instant) -> Result<MintedCode, ServeError> {
        self.sign_in().mint_login_code(now, None)
    }

    /// A login code `minter` asks for. A browser's is bound to it: minted
    /// only while it is signed in, and redeemed only while it still is.
    /// Neither its sign-out nor signing out every device can come between
    /// the check and the mint, and signing out every device after it spends
    /// the code. `None` for a browser that was signed out.
    pub(crate) fn mint_login_code_by(
        &self,
        minter: &Principal,
        now: Instant,
    ) -> Result<Option<MintedCode>, ServeError> {
        let Principal::Device(device) = minter else {
            return self.mint_login_code(now).map(Some);
        };
        let _signing = self.signing();
        self.devices
            .while_signed_in(device, Timestamp::now(), || {
                self.sign_in().mint_login_code(now, Some(device.clone()))
            })
            .transpose()
    }

    /// Signs in the browser `label` names, which keeps the token it gets
    /// until it goes unused, grows too old, or is signed out. Signing out
    /// every device cannot miss it: one that finishes after this spent its
    /// code refuses it, and one that starts after waits for its save. A code
    /// a browser minted signs nobody in once that browser is signed out.
    ///
    /// The code it spent settles as signed in by `label` from `address`, or
    /// as cancelled when it signed nobody in.
    pub(crate) fn redeem(
        &self,
        code: &str,
        label: String,
        address: String,
        now: Instant,
    ) -> Result<Redeemed, LoginRefusal> {
        let ((minter, pairing), signed_out_all) = {
            let mut sign_in = self.sign_in();
            let Some(minted_for) = sign_in.login_codes.redeem(code, now) else {
                tracing::debug!("refused an unknown or expired login code");
                return Err(LoginRefusal::Unknown);
            };
            (minted_for, sign_in.signed_out_all)
        };
        let _signing = self.signing();
        let added = self.add_device(minter.as_ref(), label.clone(), signed_out_all);
        let state = match &added {
            Ok(_) => PairingState::SignedIn { label, address },
            Err(_) => PairingState::Cancelled,
        };
        self.settle(&pairing, state);
        added.map(|(token, device)| Redeemed {
            token,
            device,
            pairing,
        })
    }

    /// Signs in a device for a code `minter` minted, unless signing out
    /// every device came between, or `minter` was signed out.
    fn add_device(
        &self,
        minter: Option<&DeviceId>,
        label: String,
        signed_out_all: u64,
    ) -> Result<(DeviceToken, DeviceId), LoginRefusal> {
        if self.sign_in().signed_out_all != signed_out_all {
            tracing::debug!("refused a login code that signing out every device spent");
            return Err(LoginRefusal::Unknown);
        }
        let refusal = |error: ServeError| {
            tracing::error!(%error, "no device for a redeemed login code");
            match error {
                ServeError::Random(_) => LoginRefusal::NoRandom,
                _ => LoginRefusal::NotSaved,
            }
        };
        let token = random_token().map_err(refusal)?;
        match self
            .devices
            .add_by(fingerprint(&token), label, Timestamp::now(), minter)
            .map_err(refusal)?
        {
            Some(device) => Ok((DeviceToken(token), device)),
            None => {
                tracing::debug!("refused a login code whose browser was signed out");
                Err(LoginRefusal::Unknown)
            }
        }
    }

    fn settle(&self, pairing: &PairingId, state: PairingState) {
        self.sign_in().settle(pairing, state);
        self.pairings_settled.send_replace(());
    }

    /// What became of `pairing`, once it settles or expires, or once `wait`
    /// runs out while it is pending. `None` when it is unknown or `asker`
    /// may not watch it.
    pub(crate) async fn pairing_state(
        &self,
        pairing: &PairingId,
        asker: &Principal,
        wait: Duration,
    ) -> Option<PairingState> {
        let mut settled = self.pairings_settled.subscribe();
        let waited = time::Instant::now() + wait;
        loop {
            let expires = {
                let sign_in = self.sign_in();
                let watched = sign_in
                    .pairings
                    .get(pairing)
                    .filter(|watched| watched.watched_by(asker))?;
                match &watched.state {
                    PairingState::Pending if Instant::now() < watched.expires => watched.expires,
                    PairingState::Pending => return Some(PairingState::Expired),
                    state => return Some(state.clone()),
                }
            };
            tokio::select! {
                _ = settled.changed() => {}
                () = time::sleep_until(waited.min(time::Instant::from_std(expires))) => {
                    if time::Instant::now() >= waited {
                        return Some(PairingState::Pending);
                    }
                }
            }
        }
    }

    /// Signs out every device, and spends every login code and ticket not
    /// yet used, so a link that leaked signs nobody in after.
    pub(crate) fn sign_out_all(&self) -> Result<(), UnsavedSignOut> {
        let _signing = self.signing();
        {
            let mut sign_in = self.sign_in();
            sign_in.login_codes.clear();
            sign_in.tickets.clear();
            sign_in.socket_tickets.clear();
            sign_in.workbench_tickets.clear();
            sign_in.playback_tickets.clear();
            sign_in.signed_out_all += 1;
            for pairing in sign_in.pairings.values_mut() {
                if pairing.state == PairingState::Pending {
                    pairing.state = PairingState::Cancelled;
                }
            }
        }
        self.pairings_settled.send_replace(());
        self.devices.sign_out_all()
    }

    pub(crate) fn mint_ticket(
        &self,
        holder: Principal,
        now: Instant,
    ) -> Result<Ticket, ServeError> {
        self.sign_in().tickets.mint(now, holder).map(Ticket)
    }

    /// How the hub names `principal` to a node: a device by the label it
    /// signed in under.
    pub(crate) fn attribution(&self, principal: &Principal) -> String {
        match principal {
            Principal::Cli => COMMAND_LINE.to_owned(),
            Principal::Device(id) => self
                .devices()
                .label(id)
                .unwrap_or_else(|| SIGNED_OUT_DEVICE.to_owned()),
            Principal::Hub(caller) => caller.hub.clone(),
        }
    }

    /// Whom a fresh `ticket` was minted for, leaving it unspent.
    pub(crate) fn ticket_holder(&self, ticket: &str, now: Instant) -> Option<Principal> {
        self.sign_in().tickets.admit(ticket, now).cloned()
    }

    /// What closes the socket a fresh `ticket` opens, while its holder is
    /// still signed in.
    pub(crate) fn redeem_ticket(&self, ticket: &str, now: Instant) -> Option<CancellationToken> {
        let holder = self.sign_in().tickets.redeem(ticket, now)?;
        self.closer(&holder)
    }

    /// What ends a stream or socket `holder` opens, while it is still signed
    /// in.
    pub(crate) fn closer(&self, holder: &Principal) -> Option<CancellationToken> {
        self.devices.closer(holder, Timestamp::now())
    }

    pub(crate) fn sign_out_generation(&self) -> u64 {
        self.sign_in().signed_out_all
    }

    /// A ticket that opens the one socket to a node that `scope` names, for
    /// `holder`.
    pub(crate) fn mint_socket_ticket(
        &self,
        scope: SocketScope,
        holder: Principal,
        now: Instant,
    ) -> Result<Ticket, ServeError> {
        self.sign_in()
            .socket_tickets
            .mint(now, (scope, holder))
            .map(Ticket)
    }

    pub(crate) fn mint_workbench_ticket(
        &self,
        scope: String,
        holder: Principal,
        now: Instant,
    ) -> Result<Ticket, ServeError> {
        self.sign_in()
            .workbench_tickets
            .mint(now, (scope, holder))
            .map(Ticket)
    }

    pub(crate) fn redeem_workbench_ticket(
        &self,
        ticket: &str,
        scope: &str,
        now: Instant,
    ) -> Option<CancellationToken> {
        let (minted_for, holder) = self.sign_in().workbench_tickets.redeem(ticket, now)?;
        if minted_for != scope {
            return None;
        }
        self.closer(&holder)
    }

    /// A ticket a media element sends with every request for the resource
    /// at `scope`, until it expires or `holder` is signed out.
    pub(crate) fn mint_playback_ticket(
        &self,
        scope: String,
        holder: Principal,
        now: Instant,
    ) -> Result<Ticket, ServeError> {
        self.sign_in()
            .playback_tickets
            .mint(now, (scope, holder))
            .map(Ticket)
    }

    /// What ends a reply to a fresh playback `ticket` for `scope`, while its
    /// holder is still signed in. The ticket stays good for the next request.
    pub(crate) fn admit_playback_ticket(
        &self,
        ticket: &str,
        scope: &str,
        now: Instant,
    ) -> Option<CancellationToken> {
        let holder = {
            let sign_in = self.sign_in();
            let (minted_for, holder) = sign_in.playback_tickets.admit(ticket, now)?;
            (minted_for == scope).then(|| holder.clone())?
        };
        self.closer(&holder)
    }

    /// Whom a fresh socket `ticket` was minted for, when it was minted for
    /// the socket `opening` names, and what ends the socket once they are
    /// signed out. The ticket is spent whatever it opens.
    pub(crate) fn redeem_socket_ticket(
        &self,
        ticket: &str,
        opening: &SocketScope,
        now: Instant,
    ) -> Option<(Principal, CancellationToken)> {
        let (scope, holder) = self.sign_in().socket_tickets.redeem(ticket, now)?;
        if scope != *opening {
            return None;
        }
        self.closer(&holder).map(|closed| (holder, closed))
    }

    fn principal(&self, headers: &HeaderMap) -> Option<Principal> {
        bearer_tokens(headers).find_map(|token| {
            if self.secret.admits(token) {
                Some(Principal::Cli)
            } else {
                self.devices
                    .admit_saving_later(fingerprint(token), Timestamp::now())
                    .map(Principal::Device)
            }
        })
    }

    pub(crate) fn holds_secret(&self, headers: &HeaderMap) -> bool {
        bearer_tokens(headers).any(|token| self.secret.admits(token))
    }

    /// What proves this server signed `message` for `purpose`, until every
    /// device is next signed out.
    pub(crate) fn seal(&self, purpose: &str, message: &[u8]) -> Vec<u8> {
        self.mac(purpose, message).finalize().into_bytes().to_vec()
    }

    /// Whether `seal` is what [`Auth::seal`] makes of `message`, compared
    /// in constant time.
    pub(crate) fn opens(&self, purpose: &str, message: &[u8], seal: &[u8]) -> bool {
        self.mac(purpose, message).verify_slice(seal).is_ok()
    }

    /// A digest of `message` for `purpose` that only this server computes,
    /// which stays while its secret does, so it tells two values apart
    /// without revealing either.
    pub(crate) fn keyed_digest(&self, purpose: &str, message: &[u8]) -> Vec<u8> {
        let mut mac = self.keyed(purpose);
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }

    fn mac(&self, purpose: &str, message: &[u8]) -> Hmac<Sha256> {
        let generation = self.sign_in().signed_out_all;
        let mut mac = self.keyed(purpose);
        mac.update(&generation.to_be_bytes());
        mac.update(message);
        mac
    }

    fn keyed(&self, purpose: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.0.as_bytes()).expect(ANY_KEY);
        mac.update(purpose.as_bytes());
        mac.update(&[PURPOSE_END]);
        mac
    }

    fn sign_in(&self) -> MutexGuard<'_, SignIn> {
        self.sign_in.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn signing(&self) -> MutexGuard<'_, ()> {
        self.signing.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn random_token() -> Result<String, ServeError> {
    let mut bytes = [0; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(ServeError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Whether `text` is what [`random_token`] returns: the base64url encoding
/// of exactly that many bytes.
pub(crate) fn is_token(text: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(text)
        .is_ok_and(|bytes| bytes.len() == TOKEN_BYTES)
}

pub(crate) fn fingerprint(token: &str) -> Fingerprint {
    Sha256::digest(token.as_bytes()).into()
}

fn bearer_token(authorization: &str) -> Option<&str> {
    let (scheme, separated) = authorization.split_at_checked(BEARER_SCHEME.len())?;
    scheme
        .eq_ignore_ascii_case(BEARER_SCHEME)
        .then_some(separated)?
        .strip_prefix(BEARER_SEPARATOR)
}

fn bearer_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(AUTHORIZATION)
        .iter()
        .filter_map(|value| bearer_token(value.to_str().ok()?))
}

/// Whom the server answers: `localhost`, loopback, the addresses it listens
/// on, and the names and addresses `[serve] allowed_hosts` lists. A page on
/// another site that a DNS name resolves to this machine reaches the server
/// under that name, so any other name gets no answer. Any port passes, for a
/// tunnel such as `ssh -L` that forwards from another one.
pub(crate) struct Hosts {
    addresses: Vec<IpAddr>,
    configured: Vec<IpAddr>,
    names: Vec<String>,
}

impl Hosts {
    pub(crate) fn new(addresses: Vec<IpAddr>, allowed: &[Host<String>]) -> Self {
        let mut names = Vec::new();
        let mut configured = Vec::new();
        for host in allowed {
            match host {
                Host::Domain(name) => names.push(name.clone()),
                Host::Ipv4(ip) => configured.push((*ip).into()),
                Host::Ipv6(ip) => configured.push(IpAddr::from(*ip).to_canonical()),
            }
        }
        Self {
            addresses,
            configured,
            names,
        }
    }

    fn admits(&self, host: &str) -> bool {
        let (admitted, port) = match host.strip_prefix('[') {
            Some(bracketed) => {
                let Some((address, port)) = bracketed.split_once(']') else {
                    return false;
                };
                let admitted = address
                    .parse::<Ipv6Addr>()
                    .is_ok_and(|ip| self.admits_address(ip.into()));
                (admitted, port)
            }
            None => {
                let (name, port) = host.split_at(host.find(':').unwrap_or(host.len()));
                let admitted = match name.parse::<Ipv4Addr>() {
                    Ok(ip) => self.admits_address(ip.into()),
                    Err(_) => self.admits_name(name),
                };
                (admitted, port)
            }
        };
        admitted
            && (port.is_empty()
                || port.strip_prefix(':').is_some_and(|digits| {
                    digits.bytes().all(|byte| byte.is_ascii_digit())
                        && digits.parse::<u16>().is_ok()
                }))
    }

    fn admits_address(&self, ip: IpAddr) -> bool {
        ip.is_loopback() || self.addresses.contains(&ip) || self.configures_address(ip)
    }

    fn admits_name(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case(LOCALHOST) || self.configures_name(name)
    }

    /// Whether `[serve] allowed_hosts` lists the IP address `ip`, as against
    /// one the server found on its own interfaces.
    pub(crate) fn configures_address(&self, ip: IpAddr) -> bool {
        self.configured.contains(&ip.to_canonical())
    }

    /// Whether `[serve] allowed_hosts` lists the DNS name `name`.
    pub(crate) fn configures_name(&self, name: &str) -> bool {
        self.names
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
    }
}

/// How `request` reached the server. Only the tunnel's connections say
/// [`Ingress::Connect`], so a request that says nothing came directly.
fn ingress(request: &Request) -> Ingress {
    request
        .extensions()
        .get::<Ingress>()
        .copied()
        .unwrap_or(Ingress::Direct)
}

/// The host a request names: its URI's authority, where HTTP/2 puts
/// `:authority` and sends no `Host` field, else its one `Host` field. A
/// request with two Host fields, or a Host field and an authority that
/// differ, could name a known host in the one a check reads and another in
/// the one a proxy or handler reads, so it names none.
pub(crate) fn request_host<'a>(uri: &'a Uri, headers: &'a HeaderMap) -> Option<&'a str> {
    let mut fields = headers.get_all(HOST).iter();
    let field = match (fields.next(), fields.next()) {
        (None, _) => None,
        (Some(field), None) => Some(field.to_str().ok()?),
        (Some(_), Some(_)) => return None,
    };
    match (uri.authority().map(Authority::as_str), field) {
        (Some(authority), Some(field)) => authority.eq_ignore_ascii_case(field).then_some(field),
        (authority, field) => authority.or(field),
    }
}

/// One request through the `caudra connect` tunnel names its host and no
/// other.
pub(crate) async fn require_known_host(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let host = request_host(request.uri(), request.headers());
    let ingress = ingress(&request);
    if host.is_some_and(|host| match ingress {
        Ingress::Direct => state.hosts.admits(host),
        Ingress::Connect => state.connect.admits_host(host),
    }) {
        return next.run(request).await;
    }
    tracing::debug!(host = ?host.map(redact), "{UNKNOWN_HOST_REFUSED}");
    (StatusCode::MISDIRECTED_REQUEST, UNKNOWN_HOST).into_response()
}

/// A browser names the page that sends a request in its one Origin field. A
/// page this server served has the origin of the Host it asked for, which
/// the Host check admitted, over HTTPS when it came through the `caudra
/// connect` tunnel, and a page on another origin may stand in only when
/// `allowed` lists it.
fn same_origin(uri: &Uri, headers: &HeaderMap, ingress: Ingress, allowed: &[String]) -> bool {
    let Some(origin) = single(headers, ORIGIN) else {
        return false;
    };
    let scheme = match ingress {
        Ingress::Direct => HTTP_SCHEME,
        Ingress::Connect => HTTPS_SCHEME,
    };
    allowed.iter().any(|allowed| allowed == origin)
        || request_host(uri, headers).is_some_and(|host| {
            origin
                .strip_prefix(scheme)
                .is_some_and(|origin_host| origin_host.eq_ignore_ascii_case(host))
        })
}

/// Every request that may change something, and every socket upgrade, comes
/// from a page this server served. A browser always names the page in
/// `Origin` for these, so a request without one is the command line's, and
/// is let through only with the secret.
pub(crate) async fn require_same_origin(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if admits_origin(&state, &request) {
        return next.run(request).await;
    }
    foreign_origin(&request)
}

/// Machine callers omit Origin. Browser callers must still name an admitted origin.
pub(crate) async fn require_ingress_origin(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if !request.headers().contains_key(ORIGIN) || admits_origin(&state, &request) {
        return next.run(request).await;
    }
    foreign_origin(&request)
}

/// The node route's half of [`require_same_origin`]: the hub judged the
/// origin, and the node refuses what it did not admit.
pub(crate) async fn require_admitted_origin(request: Request, next: Next) -> Response {
    if request
        .extensions()
        .get::<Caller>()
        .is_some_and(|caller| caller.same_origin)
    {
        return next.run(request).await;
    }
    foreign_origin(&request)
}

fn admits_origin(state: &AppState, request: &Request) -> bool {
    let headers = request.headers();
    let reads =
        matches!(*request.method(), Method::GET | Method::HEAD) && !headers.contains_key(UPGRADE);
    reads
        || same_origin(
            request.uri(),
            headers,
            ingress(request),
            &state.allowed_origins,
        )
        || (!headers.contains_key(ORIGIN) && state.auth.holds_secret(headers))
}

fn foreign_origin(request: &Request) -> Response {
    tracing::debug!(
        origin = ?request
            .headers()
            .get(ORIGIN)
            .map(|origin| redact(&String::from_utf8_lossy(origin.as_bytes())).into_owned()),
        method = %request.method(),
        route = route(request),
        "{FOREIGN_ORIGIN_REFUSED}"
    );
    (StatusCode::FORBIDDEN, FOREIGN_ORIGIN).into_response()
}

/// What the hub tells a node of the caller of `request`.
pub(crate) fn caller(state: &AppState, request: &Request) -> Caller {
    let principal = state.auth.principal(request.headers());
    let session = principal
        .as_ref()
        .filter(|principal| matches!(principal, Principal::Cli))
        .and_then(|_| {
            proven_session(
                &state.state_dir,
                request.extensions().get(),
                request.headers(),
            )
        });
    Caller {
        principal,
        same_origin: admits_origin(state, request),
        session,
    }
}

/// The session `headers` claim to act for, unproven.
pub(crate) fn claimed_session(headers: &HeaderMap) -> Option<SessionId> {
    headers.get(SESSION_HEADER)?.to_str().ok()?.parse().ok()
}

/// The session `headers` claim, once the process at the other end of this server's own socket holds
/// its lease. Each request asks the kernel afresh whether that process holds it, then checks that
/// the process with the connecting ID is still the one that connected, so a process that reused the
/// ID of an exited one cannot pass for it.
///
/// This separates sessions from each other and from processes that only hold the server's secret.
/// It is no boundary against a process of the same user that can rewrite the state directory or
/// trace another process.
#[cfg(caudra_computers)]
pub(crate) fn proven_session(
    state_dir: &StateDir,
    peer: Option<&Peer>,
    headers: &HeaderMap,
) -> Option<SessionId> {
    let Some(Peer::ControlSocket(ControlPeer {
        process: Some(PeerProcess { pid, started }),
    })) = peer
    else {
        return None;
    };
    let session = claimed_session(headers)?;
    match holds_session_lease(state_dir, session, *pid) {
        Ok(true) => {
            if process_started(*pid).ok() == Some(*started) {
                Some(session)
            } else {
                tracing::debug!(%session, pid, "{SESSION_PEER_GONE}");
                None
            }
        }
        Ok(false) => {
            tracing::debug!(%session, pid, "{SESSION_NOT_HELD}");
            None
        }
        Err(error) => {
            tracing::debug!(%session, pid, %error, "{SESSION_NOT_READ}");
            None
        }
    }
}

/// No session is proven where the kernel does not name a lock's holders.
#[cfg(not(caudra_computers))]
pub(crate) fn proven_session(
    _state_dir: &StateDir,
    _peer: Option<&Peer>,
    _headers: &HeaderMap,
) -> Option<SessionId> {
    None
}

/// The space an agent's call comes from: the one `session` is stored under, else the one that
/// `caller` says. A space this machine does not have refuses the call.
pub(crate) async fn calling_space(
    state_dir: &StateDir,
    session: Option<&str>,
    caller: CallerSpace,
) -> Result<SpaceContext, String> {
    let state_dir = state_dir.clone();
    let session = session.and_then(|session| session.parse().ok());
    spawn_blocking(move || SpaceContext::enter_caller(&state_dir, session, caller))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|refusal| match refusal {
            Refusal::Gone => UNKNOWN_SPACE.to_owned(),
            refusal => refusal.to_string(),
        })
}

/// Refuses a session's agent what only the user may see, once there are spaces to keep apart.
pub(crate) async fn person_only(
    State(state_dir): State<StateDir>,
    request: Request,
    next: Next,
) -> Response {
    let agent = request
        .extensions()
        .get::<Caller>()
        .is_some_and(|caller| caller.session.is_some());
    if agent {
        let divided = spawn_blocking(move || is_divided(&state_dir)).await;
        if !matches!(divided, Ok(Ok(false))) {
            tracing::debug!(route = route(&request), "{PERSON_ONLY_REFUSED}");
            return (StatusCode::FORBIDDEN, PERSON_ONLY).into_response();
        }
    }
    next.run(request).await
}

/// The template of the route a request matched, never its path, which may carry a ticket or a
/// capability. A request no route matched has none.
fn route(request: &Request) -> Option<&str> {
    request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
}

/// What a request without a credential that is still good gets.
pub(crate) fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, BEARER_SCHEME)],
        UNAUTHORIZED,
    )
        .into_response()
}

pub(crate) async fn require_credential(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(principal) = state.auth.principal(request.headers()) else {
        tracing::debug!(route = route(&request), "{NO_CREDENTIAL_REFUSED}");
        return unauthorized();
    };
    if let Some(route) = Route::of(&request) {
        state
            .auth
            .devices()
            .routes()
            .seen(&principal, route.clone());
        request.extensions_mut().insert(route);
    }
    request.extensions_mut().insert(principal);
    next.run(request).await
}

/// The node route's half of [`require_credential`]: the hub named the
/// principal, if the request carried a credential that is still good.
pub(crate) async fn require_principal(mut request: Request, next: Next) -> Response {
    let principal = request
        .extensions()
        .get::<Caller>()
        .and_then(|caller| caller.principal.clone());
    let Some(principal) = principal else {
        tracing::debug!(route = route(&request), "{NO_CREDENTIAL_REFUSED}");
        return unauthorized();
    };
    if principal.acting().is_none() && !hub_reads_on_its_own(&request) {
        tracing::debug!(route = route(&request), "{HUB_OWN_WORK_REFUSED}");
        return (StatusCode::FORBIDDEN, HUB_OWN_WORK).into_response();
    }
    request.extensions_mut().insert(principal);
    next.run(request).await
}

/// Whether `request` is one of the reads the hub makes for no one.
fn hub_reads_on_its_own(request: &Request) -> bool {
    request.method() == Method::GET
        && route(request).is_some_and(|route| HUB_OWN_READS.contains(&route))
}

pub(crate) async fn require_cli(request: Request, next: Next) -> Response {
    if request.extensions().get::<Principal>() == Some(&Principal::Cli) {
        return next.run(request).await;
    }
    tracing::debug!(route = route(&request), "{CLI_ONLY_REFUSED}");
    (StatusCode::FORBIDDEN, CLI_ONLY).into_response()
}

/// [`require_cli`], or a hub over its link acting for its own command line.
#[cfg(any(test, caudra_computers))]
pub(crate) async fn require_command_line(request: Request, next: Next) -> Response {
    if request
        .extensions()
        .get::<Principal>()
        .is_some_and(|principal| principal.acting() == Some(Acting::Cli))
    {
        return next.run(request).await;
    }
    tracing::debug!(route = route(&request), "{CLI_ONLY_REFUSED}");
    (StatusCode::FORBIDDEN, CLI_ONLY).into_response()
}

#[cfg(test)]
pub(crate) mod tests {
    use http::header::{AUTHORIZATION, CONNECTION, COOKIE, HOST, SET_COOKIE};
    use std::net::SocketAddr;
    use std::sync::atomic::Ordering;

    use axum::Router;
    use axum::body::Body;
    use axum::middleware;
    use axum::routing::any;
    use caudra_connect::label::{Label, REDACTED_LABEL};
    use caudra_link::identity::random_id;
    use futures_lite::future;
    use http::{HeaderName, Method, StatusCode};
    use hyper::service::Service;
    use hyper_util::service::TowerToHyperService;
    use tempfile::TempDir;
    use test_case::test_case;
    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;

    use super::*;
    use crate::Access;
    use crate::acp_socket::TICKET_PATH;
    use crate::addresses::ADDRESSES_PATH;
    use crate::browser::STATUS_PATH as BROWSER_STATUS_PATH;
    use crate::connect::{
        CONNECT_DISABLE_PATH, CONNECT_PATH, DIRECT_GATHER_PATH, DIRECT_PUNCH_PATH,
    };
    use crate::device_proof::{CHALLENGE_PATH, PAIRING_PATH};
    use crate::device_sessions::{LOOK_PATH, SEEN_PATH};
    use crate::devices::{DEVICE_PATH, DEVICES_PATH, SIGN_OUT_NOT_SAVED, SIGN_OUT_UNTIL_RESTART};
    use crate::docs::{DOCS_PATH, DOCS_SEARCH_PATH};
    use crate::events::EVENTS_PATH;
    use crate::grouped::{PROJECT_SESSIONS_PATH, WORKTREE_SESSIONS_PATH};
    use crate::hub_name::HUB_PATH;
    use crate::inbox::PUT_OFF_PATH;
    use crate::instance::SERVE_DIRECTORY;
    use crate::integrations::{
        APPROVE_WORKFLOWS_PATH, AUTO_MERGE_PATH, BRANCH_PATH, CHANGE_LABELS_PATH,
        CHANGE_REQUEST_PATH, CHANGE_REQUEST_SEARCH_PATH, CHANGE_REQUEST_STATS_PATH,
        CHANGE_REQUESTS_PATH, CHECKOUT_SOURCE_PATH, CHECKS_PATH, COMMENT_PATH, COMMENTS_PATH,
        CONNECTION_PATH, CONNECTION_PROBE_PATH, CONNECTIONS_PATH, FILE_PATH, FILES_PATH,
        INTEGRATIONS_PATH, ISSUE_PATH, ISSUES_PATH, LABELS_PATH, MENTIONS_PATH, MERGE_PATH,
        OWNERS_PATH, REACTIONS_PATH, REFERENCES_PATH, REPLIES_PATH, REPOSITORIES_PATH,
        REPOSITORY_PATH, RESOLVED_PATH, REVERT_PATH, REVIEWER_CANDIDATES_PATH, REVIEWERS_PATH,
        REVIEWS_PATH, STATE_PATH, THREADS_PATH, UPDATE_BRANCH_PATH, VIEWED_PATH,
    };
    use crate::interfaces::pair_interfaces;
    use crate::manage::CAPABILITIES_PATH;
    use crate::manage::provider_accounts::{
        PROVIDER_ACCOUNTS_PATH, PROVIDER_ACCOUNTS_REFRESH_PATH,
    };
    use crate::notification_policy::{NOTIFICATIONS_PATH, SESSION_NOTIFICATIONS_PATH};
    use crate::pairing::{DEVICE_INVITATION_PATH, DEVICE_INVITATIONS_PATH};
    use crate::projects::{
        self, PROJECT_PATH, PROJECT_WORKTREES_PATH, SESSION_PATH, WORKTREE_PATH,
    };
    use crate::push::{FOLLOW_PATH, FOLLOWS_PATH, SELF_PUSH_PATH, TEST_PUSH_PATH, VAPID_PATH};
    use crate::remote_media::{MEDIA_PATH, TICKETS_PATH};
    use crate::restart::RESTART_PATH;
    use crate::routes::{INFO_PATH, LOGIN_CODE_FIELD, LOGIN_CODE_PATH, LOGIN_PATH, SHUTDOWN_PATH};
    use crate::session_hosts::SESSION_HOSTS_PATH;
    use crate::sessions::{HELD_PATH, PROJECTS_PATH, SEARCH_PATH, search_path};
    use crate::spaces::{
        ACCESS_PATH, ACTIVITY_PATH, ALLOW_PATH, BLOCK_PATH, CHOICES_PATH, HISTORY_PATH, ITEMS_PATH,
        SPACE_ITEMS_PATH, SPACE_PATH, SPACES_PATH, UNDO_PATH,
    };
    use crate::take_over::TAKE_OVER_PATH;
    use crate::terminal::{
        TERMINAL_CONNECT_PATH, TERMINAL_PATH, TERMINAL_TICKET_PATH, TERMINALS_PATH,
    };
    use crate::test_server::{PAGE_PATH, TestServer, own_acp_path, self_path};
    use crate::workbench::{
        DRAWING_EXPORT_PATH, OVERVIEW_PATH, PDF_DIFF_PATH, PUBLISH_PATH, SHEET_CONVERT_PATH,
        TEMPLATES_PATH,
    };

    const WRONG_TOKEN: &str = "not-a-credential";
    const BROWSER_STATUS: &str = "/browser/project/status";
    const TERMINAL_TICKET: &str = "/terminals/1/ticket";
    const SEARCHED_WORD: &str = "deploy";
    const ID_SEGMENT: &str = "{id}";
    const ANY_ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const LOWERCASE_SCHEME: &str = "bearer";
    const COOKIE_NAME: &str = "caudra_serve";
    const LABEL: &str = "Firefox on Linux";
    const ADDRESS: &str = "192.168.1.9:51000";
    const ONE_SECOND: Duration = Duration::from_secs(1);
    const WRONG_CODE_FLOOD: usize = 1000;
    const SOCKET_PATH: &str = "/api/n/self/terminals/1/connect";
    const SOCKET_PARENT: &str = "/api/n/self/terminals/1/";
    const INSTANCE: &str = "one";
    const OTHER_INSTANCE: &str = "two";
    const OTHER_SOCKET_PATH: &str = "/api/n/self/terminals/2/connect";
    const SCOPE: &str = "/api/n/self/media/one/play";
    const OTHER_SCOPE: &str = "/api/n/self/media/other/play";
    const PLAYBACK_REQUESTS: usize = 3;
    const FOREIGN_PAGE: &str = "http://evil.example";
    const FOREIGN_NAME: &str = "evil.example";
    const ALLOWED_PAGE: &str = "https://caudra.tail0.ts.net";
    const ALLOWED_NAME: &str = "caudra.tail0.ts.net";
    const LAN_ADDRESS: &str = "10.0.58.22";
    const OTHER_LAN_ADDRESS: &str = "10.0.58.23";
    const SOCKETS_LEFT_OPEN: &str = "a signed-out device's sockets stayed open";
    const WEBSOCKET: &str = "websocket";
    const UPGRADE_TOKEN: &str = "Upgrade";
    const CONNECT_HOST: &str = "quiet-otter.d.caudra.net";
    const CONNECT_URI: &str = "https://quiet-otter.d.caudra.net/api/info";
    const LAN_INTERFACE: &str = "eth0";
    const LAN_PAIR_ADDRESS: &str = "10.0.58.22:22837";
    /// 256 bits: out of reach of guessing, at any rate, from anywhere.
    const INTERNET_CODE_BYTES: usize = 32;
    /// Every hub route under `/api` that a credential guards, each method it
    /// takes. Kept by hand, as axum lists no router's routes: every `/api`
    /// route the hub or a node gains must be listed here or in `NODE_ROUTES`,
    /// or these tests never check it.
    const DOCS_GUIDE_PAGE: &str = "/api/docs/pages/guide";
    const HUB_ROUTES: [(Method, &str); 97] = [
        (Method::GET, ADDRESSES_PATH),
        (Method::POST, DIRECT_PUNCH_PATH),
        (Method::POST, DIRECT_GATHER_PATH),
        (Method::GET, VAPID_PATH),
        (Method::PUT, SELF_PUSH_PATH),
        (Method::DELETE, SELF_PUSH_PATH),
        (Method::GET, SELF_PUSH_PATH),
        (Method::POST, TEST_PUSH_PATH),
        (Method::POST, crate::push::ANSWER_PATH),
        (Method::GET, FOLLOWS_PATH),
        (Method::PUT, FOLLOW_PATH),
        (Method::DELETE, FOLLOW_PATH),
        (Method::GET, SEEN_PATH),
        (Method::PUT, LOOK_PATH),
        (Method::GET, NOTIFICATIONS_PATH),
        (Method::PUT, NOTIFICATIONS_PATH),
        (Method::PUT, SESSION_NOTIFICATIONS_PATH),
        (Method::GET, CONNECT_PATH),
        (Method::POST, CONNECT_PATH),
        (Method::DELETE, CONNECT_PATH),
        (Method::POST, CONNECT_DISABLE_PATH),
        (Method::GET, INFO_PATH),
        (Method::PATCH, HUB_PATH),
        (Method::GET, DOCS_PATH),
        (Method::GET, DOCS_GUIDE_PAGE),
        (Method::GET, DOCS_SEARCH_PATH),
        (Method::POST, TICKET_PATH),
        (Method::GET, EVENTS_PATH),
        (Method::GET, DEVICES_PATH),
        (Method::DELETE, DEVICES_PATH),
        (Method::DELETE, DEVICE_PATH),
        (Method::POST, DEVICE_INVITATIONS_PATH),
        (Method::GET, DEVICE_INVITATION_PATH),
        (Method::POST, LOGIN_CODE_PATH),
        (Method::POST, SHUTDOWN_PATH),
        (Method::POST, RESTART_PATH),
        (Method::GET, SESSION_HOSTS_PATH),
        (Method::POST, SESSION_HOSTS_PATH),
        (Method::GET, INTEGRATIONS_PATH),
        (Method::POST, CONNECTIONS_PATH),
        (Method::DELETE, CONNECTION_PATH),
        (Method::POST, CONNECTION_PROBE_PATH),
        (Method::GET, CHANGE_REQUESTS_PATH),
        (Method::POST, CHANGE_REQUESTS_PATH),
        (Method::GET, REPOSITORY_PATH),
        (Method::GET, CHANGE_REQUEST_PATH),
        (Method::GET, CHECKS_PATH),
        (Method::GET, FILES_PATH),
        (Method::GET, FILE_PATH),
        (Method::GET, THREADS_PATH),
        (Method::POST, COMMENTS_PATH),
        (Method::POST, REPLIES_PATH),
        (Method::PUT, RESOLVED_PATH),
        (Method::POST, REVIEWS_PATH),
        (Method::POST, MERGE_PATH),
        (Method::PUT, STATE_PATH),
        (Method::GET, ISSUES_PATH),
        (Method::GET, ISSUE_PATH),
        (Method::PATCH, CHANGE_REQUEST_PATH),
        (Method::PATCH, COMMENT_PATH),
        (Method::DELETE, COMMENT_PATH),
        (Method::PUT, REACTIONS_PATH),
        (Method::GET, REVIEWER_CANDIDATES_PATH),
        (Method::POST, REVIEWERS_PATH),
        (Method::GET, LABELS_PATH),
        (Method::POST, CHANGE_LABELS_PATH),
        (Method::POST, UPDATE_BRANCH_PATH),
        (Method::DELETE, BRANCH_PATH),
        (Method::PUT, AUTO_MERGE_PATH),
        (Method::POST, REVERT_PATH),
        (Method::POST, APPROVE_WORKFLOWS_PATH),
        (Method::GET, VIEWED_PATH),
        (Method::PUT, VIEWED_PATH),
        (Method::GET, CHECKOUT_SOURCE_PATH),
        (Method::POST, CHANGE_REQUEST_SEARCH_PATH),
        (Method::POST, CHANGE_REQUEST_STATS_PATH),
        (Method::GET, REFERENCES_PATH),
        (Method::GET, MENTIONS_PATH),
        (Method::GET, REPOSITORIES_PATH),
        (Method::POST, REPOSITORIES_PATH),
        (Method::GET, OWNERS_PATH),
        (Method::POST, TICKETS_PATH),
        (Method::GET, PAIRING_PATH),
        (Method::GET, SPACES_PATH),
        (Method::POST, SPACES_PATH),
        (Method::PATCH, SPACE_PATH),
        (Method::DELETE, SPACE_PATH),
        (Method::GET, ITEMS_PATH),
        (Method::PUT, SPACE_ITEMS_PATH),
        (Method::POST, ALLOW_PATH),
        (Method::POST, BLOCK_PATH),
        (Method::GET, ACTIVITY_PATH),
        (Method::GET, HISTORY_PATH),
        (Method::POST, UNDO_PATH),
        (Method::GET, CHOICES_PATH),
        (Method::POST, ACCESS_PATH),
        (Method::POST, PUT_OFF_PATH),
    ];
    /// Every node route that a credential guards, relative to its node.
    const NODE_ROUTES: [(Method, &str); 33] = [
        (Method::GET, CAPABILITIES_PATH),
        (Method::GET, PROVIDER_ACCOUNTS_PATH),
        (Method::POST, PROVIDER_ACCOUNTS_REFRESH_PATH),
        (Method::GET, SEARCH_PATH),
        (Method::GET, HELD_PATH),
        (Method::GET, PROJECTS_PATH),
        (Method::GET, projects::PROJECTS_PATH),
        (Method::POST, projects::PROJECTS_PATH),
        (Method::DELETE, PROJECT_PATH),
        (Method::GET, PROJECT_WORKTREES_PATH),
        (Method::POST, PROJECT_WORKTREES_PATH),
        (Method::GET, projects::FRESH_WORKTREES_PATH),
        (Method::POST, projects::FRESH_WORKTREES_PATH),
        (Method::DELETE, WORKTREE_PATH),
        (Method::POST, projects::CLONE_PATH),
        (Method::DELETE, projects::CLONE_RUN_PATH),
        (Method::GET, projects::FOLDERS_PATH),
        (Method::POST, PUBLISH_PATH),
        (Method::GET, TEMPLATES_PATH),
        (Method::GET, OVERVIEW_PATH),
        (Method::POST, SHEET_CONVERT_PATH),
        (Method::POST, PDF_DIFF_PATH),
        (Method::POST, DRAWING_EXPORT_PATH),
        (Method::GET, PROJECT_SESSIONS_PATH),
        (Method::GET, WORKTREE_SESSIONS_PATH),
        (Method::GET, SESSION_PATH),
        (Method::PATCH, SESSION_PATH),
        (Method::POST, TAKE_OVER_PATH),
        (Method::GET, TERMINALS_PATH),
        (Method::POST, TERMINALS_PATH),
        (Method::PUT, TERMINAL_PATH),
        (Method::DELETE, TERMINAL_PATH),
        (Method::POST, TERMINAL_TICKET_PATH),
    ];

    fn api_routes() -> impl Iterator<Item = (Method, String)> {
        let hub = HUB_ROUTES.map(|(method, path)| (method, path.to_owned()));
        let node = NODE_ROUTES.map(|(method, path)| (method, self_path(path)));
        hub.into_iter().chain(node)
    }

    /// The two sockets, which take a ticket rather than `/api`'s credential.
    fn socket_paths() -> [String; 2] {
        [own_acp_path(), self_path(TERMINAL_CONNECT_PATH)]
    }

    /// The routes outside `/api`'s credential: the page, the login, the
    /// device challenge, remote media by ticket, and the sockets.
    fn open_routes() -> impl Iterator<Item = (Method, String)> {
        [
            (Method::GET, PAGE_PATH),
            (Method::POST, LOGIN_PATH),
            (Method::POST, CHALLENGE_PATH),
            (Method::GET, MEDIA_PATH),
        ]
        .map(|(method, path)| (method, path.to_owned()))
        .into_iter()
        .chain(socket_paths().map(|path| (Method::GET, path)))
    }

    enum Credential {
        Missing,
        WrongBearer,
        Secret,
        LowercaseScheme,
        TwoSpaces,
        DeviceToken,
        SecretInCookie,
    }

    enum Asker {
        Nobody,
        Browser,
        CommandLine,
    }

    fn header(credential: &Credential, server: &TestServer) -> Option<(HeaderName, String)> {
        let secret = server.server.secret().expose();
        match credential {
            Credential::Missing => None,
            Credential::WrongBearer => {
                Some((AUTHORIZATION, format!("{BEARER_SCHEME} {WRONG_TOKEN}")))
            }
            Credential::Secret => Some((AUTHORIZATION, format!("{BEARER_SCHEME} {secret}"))),
            Credential::LowercaseScheme => {
                Some((AUTHORIZATION, format!("{LOWERCASE_SCHEME} {secret}")))
            }
            Credential::TwoSpaces => Some((AUTHORIZATION, format!("{BEARER_SCHEME}  {secret}"))),
            Credential::DeviceToken => Some((
                AUTHORIZATION,
                format!("{BEARER_SCHEME} {}", server.device_token()),
            )),
            Credential::SecretInCookie => Some((COOKIE, format!("{COOKIE_NAME}={secret}"))),
        }
    }

    pub(crate) fn auth() -> (TempDir, Auth) {
        let dir = TempDir::new().unwrap();
        let devices = Devices::load(
            &dir.path().join(SERVE_DIRECTORY),
            CancellationToken::new(),
            Timestamp::now(),
        )
        .unwrap();
        (dir, Auth::new(Secret::generate().unwrap(), devices))
    }

    /// A browser signed in to `auth`, as the device it became.
    pub(crate) fn signed_in(auth: &Auth, now: Instant) -> Principal {
        let code = auth.mint_login_code(now).unwrap().code;
        let token = auth
            .redeem(&code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
            .unwrap();
        Principal::Device(
            auth.devices()
                .admit_saving_later(fingerprint(&token.token.0), Timestamp::now())
                .unwrap(),
        )
    }

    /// How many login codes `auth` would still redeem at `now`.
    pub(crate) fn redeemable_codes(auth: &Auth, now: Instant) -> usize {
        auth.sign_in()
            .login_codes
            .expiries
            .values()
            .filter(|(expiry, _)| now < *expiry)
            .count()
    }

    fn status_with(server: &TestServer, token: &str) -> StatusCode {
        server
            .send(Method::GET, INFO_PATH, |request| request.bearer_auth(token))
            .status
    }

    #[test_case(Credential::Missing, Asker::Nobody ; "missing_token")]
    #[test_case(Credential::WrongBearer, Asker::Nobody ; "wrong_token")]
    #[test_case(Credential::Secret, Asker::CommandLine ; "server_secret")]
    #[test_case(Credential::LowercaseScheme, Asker::CommandLine ; "lowercase_bearer_scheme")]
    #[test_case(Credential::TwoSpaces, Asker::Nobody ; "more_than_one_space_after_the_scheme")]
    #[test_case(Credential::DeviceToken, Asker::Browser ; "device_token")]
    #[test_case(Credential::SecretInCookie, Asker::Nobody ; "cookie_is_never_a_credential")]
    fn api_answers_by_who_asks(credential: Credential, asker: Asker) {
        let server = TestServer::start();
        let header = header(&credential, &server);
        let search = self_path(&search_path(SEARCHED_WORD, None));
        let held = self_path(HELD_PATH);
        let projects = self_path(PROJECTS_PATH);

        for (method, path, browsers_may) in [
            (Method::GET, INFO_PATH, true),
            (Method::GET, &search, true),
            (Method::GET, &held, true),
            (Method::GET, &projects, true),
            (Method::GET, DEVICES_PATH, true),
            (Method::POST, LOGIN_CODE_PATH, false),
            (Method::POST, SHUTDOWN_PATH, false),
        ] {
            let reply = server.send(method, path, |request| match &header {
                Some((name, value)) => request.header(name, value),
                None => request,
            });
            match asker {
                Asker::Nobody => {
                    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
                    assert_eq!(reply.body, UNAUTHORIZED);
                }
                Asker::Browser if !browsers_may => {
                    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
                    assert_eq!(reply.body, CLI_ONLY);
                }
                Asker::Browser | Asker::CommandLine => {
                    assert!(reply.status.is_success(), "{path}: {}", reply.status)
                }
            }
        }
    }

    #[test_case(Credential::Missing ; "missing_token")]
    #[test_case(Credential::WrongBearer ; "wrong_token")]
    #[test_case(Credential::TwoSpaces ; "more_than_one_space_after_the_scheme")]
    #[test_case(Credential::SecretInCookie ; "cookie_is_never_a_credential")]
    fn every_api_route_refuses_whoever_cannot_prove_who_they_are(credential: Credential) {
        let server = TestServer::start();
        let header = header(&credential, &server);

        for (method, path) in api_routes() {
            let path = path.replace(ID_SEGMENT, ANY_ID);
            let reply = server.send(method.clone(), &path, |request| match &header {
                Some((name, value)) => request.header(name, value),
                None => request,
            });
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{method} {path}");
            assert_eq!(reply.body, UNAUTHORIZED, "{method} {path}");
        }
    }

    #[test]
    fn login_code_signs_in_one_browser_once() {
        let server = TestServer::start();
        let code = server.login_code();

        let first = server.redeem(&code);
        let second = server.redeem(&code);

        assert_eq!(first.status, StatusCode::OK, "{}", first.body);
        assert!(first.headers.get(SET_COOKIE).is_none());
        assert_eq!(second.status, StatusCode::UNAUTHORIZED);
        assert_eq!(second.body, LOGIN_REFUSED);
    }

    #[test_case(Duration::ZERO, true ; "fresh")]
    #[test_case(LOGIN_CODE_LIFETIME - ONE_SECOND, true ; "about_to_expire")]
    #[test_case(LOGIN_CODE_LIFETIME, false ; "expired")]
    fn login_code_works_until_it_expires(age: Duration, admitted: bool) {
        let minted = Instant::now();
        let (_dir, auth) = auth();
        let code = auth.mint_login_code(minted).unwrap().code;

        assert_eq!(
            auth.redeem(&code.0, LABEL.to_owned(), ADDRESS.to_owned(), minted + age)
                .is_ok(),
            admitted
        );
    }

    #[test_case(Duration::ZERO, true ; "fresh")]
    #[test_case(TICKET_LIFETIME - ONE_SECOND, true ; "about_to_expire")]
    #[test_case(TICKET_LIFETIME, false ; "expired")]
    fn ticket_works_until_it_expires(age: Duration, admitted: bool) {
        let minted = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth.mint_ticket(Principal::Cli, minted).unwrap();

        assert_eq!(
            auth.redeem_ticket(&ticket.0, minted + age).is_some(),
            admitted
        );
    }

    #[test]
    fn ticket_works_once() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth.mint_ticket(Principal::Cli, now).unwrap();

        assert!(auth.redeem_ticket(&ticket.0, now).is_some());
        assert!(auth.redeem_ticket(&ticket.0, now).is_none());
    }

    #[test_case(Duration::ZERO, true ; "fresh")]
    #[test_case(SOCKET_TICKET_LIFETIME - ONE_SECOND, true ; "about_to_expire")]
    #[test_case(SOCKET_TICKET_LIFETIME, false ; "expired")]
    fn socket_ticket_works_until_it_expires(age: Duration, admitted: bool) {
        let minted = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth
            .mint_socket_ticket(socket(SOCKET_PATH, None), Principal::Cli, minted)
            .unwrap();

        assert_eq!(
            auth.redeem_socket_ticket(&ticket.0, &socket(SOCKET_PATH, None), minted + age)
                .is_some(),
            admitted
        );
    }

    #[test]
    fn socket_ticket_opens_its_socket_once() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth
            .mint_socket_ticket(socket(SOCKET_PATH, None), Principal::Cli, now)
            .unwrap();

        assert!(
            auth.redeem_socket_ticket(&ticket.0, &socket(SOCKET_PATH, None), now)
                .is_some()
        );
        assert!(
            auth.redeem_socket_ticket(&ticket.0, &socket(SOCKET_PATH, None), now)
                .is_none()
        );
    }

    /// A ticket opens only the socket it was minted for: not a sibling, not
    /// a path its own starts with, and not another process of the node.
    #[test_case(socket(SOCKET_PATH, Some(INSTANCE)), socket(OTHER_SOCKET_PATH, Some(INSTANCE)) ; "another_path")]
    #[test_case(socket(SOCKET_PATH, Some(INSTANCE)), socket(SOCKET_PARENT, Some(INSTANCE)) ; "its_parent")]
    #[test_case(socket(SOCKET_PARENT, None), socket(SOCKET_PATH, None) ; "below_its_path")]
    #[test_case(socket(SOCKET_PATH, Some(INSTANCE)), socket(SOCKET_PATH, Some(OTHER_INSTANCE)) ; "another_instance")]
    #[test_case(socket(SOCKET_PATH, Some(INSTANCE)), socket(SOCKET_PATH, None) ; "no_instance")]
    fn socket_ticket_offered_for_another_socket_is_spent(
        minted: SocketScope,
        offered: SocketScope,
    ) {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth
            .mint_socket_ticket(minted.clone(), Principal::Cli, now)
            .unwrap();

        assert!(
            auth.redeem_socket_ticket(&ticket.0, &offered, now)
                .is_none()
        );
        assert!(auth.redeem_socket_ticket(&ticket.0, &minted, now).is_none());
    }

    fn socket(path: &str, instance: Option<&str>) -> SocketScope {
        SocketScope {
            path: path.to_owned(),
            instance: instance.map(str::to_owned),
        }
    }

    #[test]
    fn chat_and_socket_tickets_never_stand_in_for_each_other() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let chat = auth.mint_ticket(Principal::Cli, now).unwrap();
        let terminal = auth
            .mint_socket_ticket(socket(SOCKET_PATH, None), Principal::Cli, now)
            .unwrap();

        assert!(
            auth.redeem_socket_ticket(&chat.0, &socket(SOCKET_PATH, None), now)
                .is_none()
        );
        assert!(auth.redeem_ticket(&terminal.0, now).is_none());
    }

    #[test]
    fn login_code_is_never_a_ticket() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let code = auth.mint_login_code(now).unwrap().code;

        assert!(auth.redeem_ticket(&code.0, now).is_none());
    }

    #[test]
    fn wrong_codes_never_hold_up_a_real_one() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let code = auth.mint_login_code(now).unwrap().code;

        for _ in 0..WRONG_CODE_FLOOD {
            assert_eq!(
                auth.redeem(WRONG_TOKEN, LABEL.to_owned(), ADDRESS.to_owned(), now)
                    .err(),
                Some(LoginRefusal::Unknown)
            );
        }

        assert!(
            auth.redeem(&code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
                .is_ok()
        );
    }

    #[test]
    fn signed_out_device_closes_its_sockets_and_opens_no_more() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let device = signed_in(&auth, now);
        let Principal::Device(id) = &device else {
            unreachable!()
        };
        let chat = auth.mint_ticket(device.clone(), now).unwrap();
        let terminal = auth
            .mint_socket_ticket(socket(SOCKET_PATH, None), device.clone(), now)
            .unwrap();
        let open = auth.redeem_ticket(&chat.0, now).unwrap();

        auth.devices().sign_out(id).unwrap();

        assert!(open.is_cancelled(), "{SOCKETS_LEFT_OPEN}");
        assert!(
            auth.redeem_socket_ticket(&terminal.0, &socket(SOCKET_PATH, None), now)
                .is_none()
        );
    }

    #[test]
    fn command_line_sockets_close_only_with_the_server() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth.mint_ticket(Principal::Cli, now).unwrap();
        let open = auth.redeem_ticket(&ticket.0, now).unwrap();

        auth.sign_out_all().unwrap();

        assert!(!open.is_cancelled());
    }

    #[test]
    fn signed_out_device_gets_401_at_once() {
        let server = TestServer::start();
        let leaving = server.device_token();
        let staying = server.device_token();
        let id = server.device_id(&leaving);

        let reply = server.send(Method::DELETE, &format!("{DEVICES_PATH}/{id}"), |request| {
            request.bearer_auth(&staying)
        });

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert_eq!(status_with(&server, &leaving), StatusCode::UNAUTHORIZED);
        assert_eq!(status_with(&server, &staying), StatusCode::OK);
    }

    #[test]
    fn sign_out_all_signs_out_every_browser_but_not_the_command_line() {
        let server = TestServer::start();
        let tokens = [server.device_token(), server.device_token()];
        let secret = server.server.secret().expose().to_owned();

        let reply = server.send(Method::DELETE, DEVICES_PATH, |request| {
            request.bearer_auth(&tokens[0])
        });

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        for token in &tokens {
            assert_eq!(status_with(&server, token), StatusCode::UNAUTHORIZED);
        }
        assert_eq!(status_with(&server, &secret), StatusCode::OK);
    }

    #[test]
    fn sign_out_all_spends_every_code_and_ticket() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let code = auth.mint_login_code(now).unwrap().code;
        let chat = auth.mint_ticket(Principal::Cli, now).unwrap();
        let terminal = auth
            .mint_socket_ticket(socket(SOCKET_PATH, None), Principal::Cli, now)
            .unwrap();
        let playback = auth
            .mint_playback_ticket(SCOPE.to_owned(), Principal::Cli, now)
            .unwrap();

        auth.sign_out_all().unwrap();

        assert_eq!(
            auth.redeem(&code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
                .err(),
            Some(LoginRefusal::Unknown)
        );
        assert!(auth.redeem_ticket(&chat.0, now).is_none());
        assert!(
            auth.redeem_socket_ticket(&terminal.0, &socket(SOCKET_PATH, None), now)
                .is_none()
        );
        assert!(
            auth.admit_playback_ticket(&playback.0, SCOPE, now)
                .is_none()
        );
    }

    enum Minter {
        TheCommandLine,
        TheSignedOutBrowser,
        AnotherBrowser,
    }

    /// A sign-in code a browser minted signs nobody in once that browser is
    /// signed out, while one the command line or another browser minted
    /// still does.
    #[test_case(Minter::TheCommandLine, true ; "command_line")]
    #[test_case(Minter::TheSignedOutBrowser, false ; "signed_out_browser")]
    #[test_case(Minter::AnotherBrowser, true ; "another_browser")]
    fn a_browser_code_dies_with_its_browser(minter: Minter, redeemed: bool) {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let leaving = signed_in(&auth, now);
        let staying = signed_in(&auth, now);
        let minter = match minter {
            Minter::TheCommandLine => Principal::Cli,
            Minter::TheSignedOutBrowser => leaving.clone(),
            Minter::AnotherBrowser => staying,
        };
        let code = auth.mint_login_code_by(&minter, now).unwrap().unwrap().code;
        let Principal::Device(leaving) = leaving else {
            unreachable!("a sign-in makes a device")
        };

        assert!(auth.devices().sign_out(&leaving).unwrap());

        assert_eq!(
            auth.redeem(&code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
                .is_ok(),
            redeemed
        );
    }

    #[test]
    fn a_signed_out_browser_mints_no_code() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let leaving = signed_in(&auth, now);
        let Principal::Device(id) = &leaving else {
            unreachable!("a sign-in makes a device")
        };
        assert!(auth.devices().sign_out(id).unwrap());

        assert!(auth.mint_login_code_by(&leaving, now).unwrap().is_none());
        assert_eq!(redeemable_codes(&auth, now), 0);
    }

    /// What `asker` hears of `pairing` within `wait`.
    fn told(
        auth: &Auth,
        pairing: &PairingId,
        asker: &Principal,
        wait: Duration,
    ) -> Option<PairingState> {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(auth.pairing_state(pairing, asker, wait))
    }

    fn signed_in_here() -> PairingState {
        PairingState::SignedIn {
            label: LABEL.to_owned(),
            address: ADDRESS.to_owned(),
        }
    }

    #[test]
    fn a_spent_code_tells_who_signed_in_and_from_where() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let minted = auth.mint_login_code(now).unwrap();

        let redeemed = auth
            .redeem(&minted.code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
            .unwrap();

        assert_eq!(redeemed.pairing, minted.pairing);
        assert_eq!(
            told(&auth, &minted.pairing, &Principal::Cli, Duration::ZERO),
            Some(signed_in_here())
        );
    }

    #[test]
    fn a_watcher_hears_the_sign_in_it_waits_for() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let minted = auth.mint_login_code(now).unwrap();
        let signing_in = async {
            auth.redeem(&minted.code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
                .unwrap();
        };

        let (heard, ()) = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                tokio::join!(
                    auth.pairing_state(&minted.pairing, &Principal::Cli, LOGIN_CODE_LIFETIME),
                    signing_in
                )
            });

        assert_eq!(heard, Some(signed_in_here()));
    }

    #[test_case(Duration::ZERO, PairingState::Pending ; "pending_while_fresh")]
    #[test_case(LOGIN_CODE_LIFETIME, PairingState::Expired ; "expired_once_its_lifetime_passed")]
    fn an_unspent_code_reads_pending_until_it_expires(age: Duration, state: PairingState) {
        let (_dir, auth) = auth();
        let minted = auth.mint_login_code(Instant::now() - age).unwrap();

        assert_eq!(
            told(&auth, &minted.pairing, &Principal::Cli, Duration::ZERO),
            Some(state)
        );
    }

    #[test]
    fn signing_out_every_device_cancels_every_unspent_code() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let spent = auth.mint_login_code(now).unwrap();
        auth.redeem(&spent.code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
            .unwrap();
        let unspent = auth.mint_login_code(now).unwrap();

        auth.sign_out_all().unwrap();

        let heard = [&spent, &unspent]
            .map(|minted| told(&auth, &minted.pairing, &Principal::Cli, Duration::ZERO));
        assert_eq!(
            heard,
            [Some(signed_in_here()), Some(PairingState::Cancelled)]
        );
    }

    #[test]
    fn a_code_spent_after_its_browser_signed_out_reads_cancelled() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let minter = signed_in(&auth, now);
        let minted = auth.mint_login_code_by(&minter, now).unwrap().unwrap();
        let Principal::Device(id) = &minter else {
            unreachable!("a sign-in makes a device")
        };
        assert!(auth.devices().sign_out(id).unwrap());

        assert!(
            auth.redeem(&minted.code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
                .is_err()
        );
        assert_eq!(
            told(&auth, &minted.pairing, &Principal::Cli, Duration::ZERO),
            Some(PairingState::Cancelled)
        );
    }

    enum Watcher {
        CommandLine,
        Minter,
        AnotherBrowser,
        Node,
    }

    /// The command line watches every code, a browser only the codes it
    /// minted, and a linked process none.
    #[test_case(Watcher::CommandLine, true ; "command_line")]
    #[test_case(Watcher::Minter, true ; "minter")]
    #[test_case(Watcher::AnotherBrowser, false ; "another_browser")]
    #[test_case(Watcher::Node, false ; "node")]
    fn only_the_minter_and_the_command_line_watch_a_code(watcher: Watcher, watches: bool) {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let minter = signed_in(&auth, now);
        let minted = auth.mint_login_code_by(&minter, now).unwrap().unwrap();
        let asker = match watcher {
            Watcher::CommandLine => Principal::Cli,
            Watcher::Minter => minter,
            Watcher::AnotherBrowser => signed_in(&auth, now),
            Watcher::Node => Principal::Hub(HubCaller {
                hub: LABEL.to_owned(),
                on_behalf_of: None,
            }),
        };

        let heard = told(&auth, &minted.pairing, &asker, Duration::ZERO);

        assert_eq!(heard.is_some(), watches);
    }

    #[test_case(Duration::ZERO, true ; "fresh")]
    #[test_case(PLAYBACK_TICKET_LIFETIME - ONE_SECOND, true ; "about_to_expire")]
    #[test_case(PLAYBACK_TICKET_LIFETIME, false ; "expired")]
    fn playback_ticket_works_again_until_it_expires(age: Duration, admitted: bool) {
        let minted = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth
            .mint_playback_ticket(SCOPE.to_owned(), Principal::Cli, minted)
            .unwrap();

        for _ in 0..PLAYBACK_REQUESTS {
            assert_eq!(
                auth.admit_playback_ticket(&ticket.0, SCOPE, minted + age)
                    .is_some(),
                admitted
            );
        }
    }

    #[test_case(OTHER_SCOPE, false ; "another_resource")]
    #[test_case(SCOPE, true ; "its_own_resource")]
    fn playback_ticket_opens_only_its_own_resource(scope: &str, admitted: bool) {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let ticket = auth
            .mint_playback_ticket(SCOPE.to_owned(), Principal::Cli, now)
            .unwrap();

        assert_eq!(
            auth.admit_playback_ticket(&ticket.0, scope, now).is_some(),
            admitted
        );
    }

    #[test_case(true ; "its_device_signed_out")]
    #[test_case(false ; "another_device_signed_out")]
    fn playback_ticket_ends_with_its_device(own: bool) {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let holder = signed_in(&auth, now);
        let other = signed_in(&auth, now);
        let ticket = auth
            .mint_playback_ticket(SCOPE.to_owned(), holder.clone(), now)
            .unwrap();
        let open = auth.admit_playback_ticket(&ticket.0, SCOPE, now).unwrap();
        let leaving = if own { &holder } else { &other };
        let Principal::Device(leaving) = leaving else {
            unreachable!()
        };

        auth.devices().sign_out(leaving).unwrap();

        assert_eq!(open.is_cancelled(), own);
        assert_eq!(
            auth.admit_playback_ticket(&ticket.0, SCOPE, now).is_none(),
            own
        );
    }

    #[test]
    fn playback_and_frame_tickets_never_stand_in_for_each_other() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let playback = auth
            .mint_playback_ticket(SCOPE.to_owned(), Principal::Cli, now)
            .unwrap();
        let frame = auth
            .mint_workbench_ticket(SCOPE.to_owned(), Principal::Cli, now)
            .unwrap();

        assert!(
            auth.redeem_workbench_ticket(&playback.0, SCOPE, now)
                .is_none()
        );
        assert!(auth.admit_playback_ticket(&frame.0, SCOPE, now).is_none());
    }

    #[test]
    fn link_minted_before_sign_out_all_signs_nobody_in() {
        let server = TestServer::start();
        let code = server.login_code();
        let token = server.device_token();

        let reply = server.send(Method::DELETE, DEVICES_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        let login = server.redeem(&code);
        assert_eq!(login.status, StatusCode::UNAUTHORIZED);
        assert_eq!(login.body, LOGIN_REFUSED);
    }

    #[test]
    fn sign_in_not_saved_is_refused_with_why() {
        let now = Instant::now();
        let (_dir, auth) = auth();
        let code = auth.mint_login_code(now).unwrap().code;
        auth.devices().probe.failing.store(true, Ordering::Relaxed);

        assert_eq!(
            auth.redeem(&code.0, LABEL.to_owned(), ADDRESS.to_owned(), now)
                .err(),
            Some(LoginRefusal::NotSaved)
        );
    }

    /// A sign-out the file holds neither way lasts only until a restart,
    /// which the answer says, unlike one whose file the server removed.
    #[test_case(false, false, SIGN_OUT_NOT_SAVED ; "one_with_the_list_removed")]
    #[test_case(false, true, SIGN_OUT_UNTIL_RESTART ; "one_with_the_list_kept")]
    #[test_case(true, true, SIGN_OUT_UNTIL_RESTART ; "every_with_the_list_kept")]
    fn sign_out_not_saved_says_how_long_it_holds(every: bool, removal_fails: bool, said: &str) {
        let server = TestServer::start();
        let token = server.device_token();
        let path = if every {
            DEVICES_PATH.to_owned()
        } else {
            format!("{DEVICES_PATH}/{}", server.device_id(&token))
        };
        let probe = &server.server.auth.devices().probe;
        probe.failing.store(true, Ordering::Relaxed);
        probe
            .removal_failing
            .store(removal_fails, Ordering::Relaxed);

        let reply = server.send(Method::DELETE, &path, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        let status = if removal_fails {
            StatusCode::INSUFFICIENT_STORAGE
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        assert_eq!((reply.status, reply.body.as_str()), (status, said));
        assert_eq!(status_with(&server, &token), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn restart_keeps_the_browser_signed_in() {
        let server = TestServer::start();
        let token = server.device_token();

        let restarted = server.restart();

        assert_eq!(status_with(&restarted, &token), StatusCode::OK);
    }

    #[test]
    fn every_change_and_socket_from_another_origin_is_refused() {
        let server = TestServer::start();
        let token = server.device_token();
        let changes = api_routes()
            .chain(open_routes())
            .filter(|(method, _)| *method != Method::GET)
            .map(|(method, path)| (method, path, false));
        let sockets = socket_paths().map(|path| (Method::GET, path, true));

        for (method, path, upgrades) in changes.chain(sockets) {
            let path = path.replace(ID_SEGMENT, ANY_ID);
            let reply = server.send(method.clone(), &path, |request| {
                let request = request.bearer_auth(&token).header(ORIGIN, FOREIGN_PAGE);
                if upgrades {
                    request
                        .header(CONNECTION, UPGRADE_TOKEN)
                        .header(UPGRADE, WEBSOCKET)
                } else {
                    request
                }
            });

            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
            assert_eq!(reply.body, FOREIGN_ORIGIN, "{method} {path}");
        }
        assert_eq!(status_with(&server, &token), StatusCode::OK);
    }

    #[test]
    fn every_route_refuses_a_host_it_does_not_know() {
        let server = TestServer::start();
        let token = server.device_token();

        for (method, path) in api_routes().chain(open_routes()) {
            let path = path.replace(ID_SEGMENT, ANY_ID);
            let reply = server.send(method.clone(), &path, |request| {
                request.bearer_auth(&token).header(HOST, FOREIGN_NAME)
            });

            assert_eq!(
                reply.status,
                StatusCode::MISDIRECTED_REQUEST,
                "{method} {path}"
            );
            assert_eq!(reply.body, UNKNOWN_HOST, "{method} {path}");
        }
        assert_eq!(status_with(&server, &token), StatusCode::OK);
    }

    #[test]
    fn login_from_another_origin_is_refused() {
        let server = TestServer::start();
        let code = server.login_code();

        let refused = server.send(Method::POST, LOGIN_PATH, |request| {
            request
                .header(ORIGIN, FOREIGN_PAGE)
                .json(&serde_json::json!({ LOGIN_CODE_FIELD: code }))
        });

        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert_eq!(server.redeem(&code).status, StatusCode::OK);
    }

    #[test]
    fn listed_origin_may_change_things() {
        let server = TestServer::start_with_access(Access {
            allowed_origins: vec![ALLOWED_PAGE.to_owned()],
            ..Access::default()
        });
        let token = server.device_token();

        let reply = server.send(Method::DELETE, DEVICES_PATH, |request| {
            request.bearer_auth(&token).header(ORIGIN, ALLOWED_PAGE)
        });

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    }

    #[test]
    fn read_from_another_origin_is_answered() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(&token).header(ORIGIN, FOREIGN_PAGE)
        });

        assert_eq!(reply.status, StatusCode::OK);
    }

    #[test_case(Credential::Secret, true ; "command_line_with_the_secret")]
    #[test_case(Credential::DeviceToken, false ; "browser_token")]
    #[test_case(Credential::Missing, false ; "nothing")]
    fn change_without_an_origin_needs_the_secret(credential: Credential, answered: bool) {
        let server = TestServer::start();
        let header = header(&credential, &server);

        let reply =
            server.send_without_origin(Method::POST, LOGIN_CODE_PATH, |request| match &header {
                Some((name, value)) => request.header(name, value),
                None => request,
            });

        if answered {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        } else {
            assert_eq!(reply.status, StatusCode::FORBIDDEN);
            assert_eq!(reply.body, FOREIGN_ORIGIN);
        }
    }

    /// The mobile app sends its device token and the origin of the server
    /// it targets, as a page that server served would. Nothing stands in
    /// for an Origin it leaves out.
    #[test_case(true, StatusCode::OK ; "its_targets_origin")]
    #[test_case(false, StatusCode::FORBIDDEN ; "no_origin")]
    fn device_token_changes_things_directly_only_with_its_targets_origin(
        origin: bool,
        expected: StatusCode,
    ) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = if origin {
            server.send(Method::POST, TICKET_PATH, |request| {
                request.bearer_auth(&token)
            })
        } else {
            server.send_without_origin(Method::POST, TICKET_PATH, |request| {
                request.bearer_auth(&token)
            })
        };

        assert_eq!(reply.status, expected, "{}", reply.body);
        if !origin {
            assert_eq!(reply.body, FOREIGN_ORIGIN);
        }
    }

    #[test_case("127.0.0.1:22837", true ; "ipv4_loopback")]
    #[test_case("127.9.9.9", true ; "loopback_range_without_port")]
    #[test_case("[::1]:8080", true ; "ipv6_loopback_on_a_forwarded_port")]
    #[test_case("LocalHost:22837", true ; "localhost_in_any_case")]
    #[test_case("evil.example", false ; "other_name")]
    #[test_case("127.0.0.1.evil.example", false ; "name_that_starts_like_loopback")]
    #[test_case("localhost.evil.example:22837", false ; "name_that_starts_like_localhost")]
    #[test_case("localhost.:22837", false ; "fully_qualified_localhost")]
    #[test_case("10.0.0.1:22837", false ; "other_address")]
    #[test_case("[::ffff:127.0.0.1]:22837", false ; "ipv4_mapped_loopback")]
    #[test_case("user@localhost:22837", false ; "user_info")]
    #[test_case("localhost:http", false ; "port_that_is_not_a_number")]
    #[test_case("localhost:+80", false ; "port_with_a_sign")]
    #[test_case("localhost:", false ; "empty_port")]
    #[test_case("localhost:65536", false ; "port_out_of_range")]
    #[test_case("[::1].evil.example", false ; "name_after_a_bracketed_address")]
    #[test_case("[::1", false ; "unclosed_bracket")]
    #[test_case("[127.0.0.1]:22837", false ; "bracketed_ipv4_address")]
    fn loopback_server_answers_only_loopback_hosts(host: &str, answered: bool) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, PAGE_PATH, |request| request.header(HOST, host));

        if answered {
            assert_eq!(reply.status, StatusCode::OK);
        } else {
            assert_eq!(reply.status, StatusCode::MISDIRECTED_REQUEST);
            assert_eq!(reply.body, UNKNOWN_HOST);
        }
    }

    #[test_case("10.0.58.22:22837", true ; "bound_address")]
    #[test_case("10.0.58.22", true ; "bound_address_without_port")]
    #[test_case("caudra.tail0.ts.net", true ; "listed_name")]
    #[test_case("CAUDRA.tail0.ts.net:443", true ; "listed_name_in_any_case")]
    #[test_case("127.0.0.1:22837", true ; "loopback_still")]
    #[test_case("10.0.58.23:22837", false ; "another_address_on_the_network")]
    #[test_case("caudra.tail0.ts.net.evil.example", false ; "name_that_starts_like_a_listed_one")]
    #[test_case("evil.example", false ; "other_name")]
    fn server_on_the_network_answers_its_address_and_listed_names(host: &str, answered: bool) {
        let hosts = Hosts::new(
            vec![LAN_ADDRESS.parse().unwrap()],
            &[Host::parse(ALLOWED_NAME).unwrap()],
        );

        assert_eq!(hosts.admits(host), answered);
    }

    #[test]
    fn listed_address_is_answered() {
        let hosts = Hosts::new(Vec::new(), &[Host::parse(OTHER_LAN_ADDRESS).unwrap()]);

        assert!(hosts.admits(&format!("{OTHER_LAN_ADDRESS}:22837")));
    }

    #[test]
    fn every_address_bind_answers_each_interface_address_of_its_family() {
        let interfaces = if_addrs::get_if_addrs().unwrap();
        let addresses = pair_interfaces(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0), false)
            .into_iter()
            .map(|interface| interface.address.ip())
            .collect();
        let hosts = Hosts::new(addresses, &[]);

        for interface in &interfaces {
            let host = match interface.ip() {
                IpAddr::V4(ip) => format!("{ip}:22837"),
                IpAddr::V6(ip) => format!("[{ip}]:22837"),
            };
            let answered = interface.is_loopback() || interface.ip().is_ipv4();
            assert_eq!(hosts.admits(&host), answered, "{host}");
        }
    }

    #[test_case(&["localhost", "localhost"] ; "loopback_twice")]
    #[test_case(&["127.0.0.1", "evil.example"] ; "loopback_then_another_host")]
    fn request_with_more_than_one_host_is_misdirected(hosts: &[&str]) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, PAGE_PATH, |request| {
            hosts
                .iter()
                .fold(request, |request, host| request.header(HOST, *host))
        });

        assert_eq!(reply.status, StatusCode::MISDIRECTED_REQUEST);
        assert_eq!(reply.body, UNKNOWN_HOST);
    }

    #[test_case("" ; "empty")]
    #[test_case("AAAA" ; "too_short")]
    #[test_case("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" ; "too_long")]
    #[test_case("+/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" ; "other_alphabet")]
    #[test_case("\u{1b}[2JAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" ; "escape_sequence")]
    fn secret_is_only_what_a_server_writes(text: &str) {
        assert_eq!(Secret::try_from(text.to_owned()).err(), Some(NOT_A_SECRET));
    }

    /// A page through the tunnel came over HTTPS, and one directly over
    /// plain HTTP, so neither origin stands in for the other.
    #[test_case(Ingress::Direct, "http://quiet-otter.d.caudra.net", true ; "plain_page_directly")]
    #[test_case(Ingress::Direct, "https://quiet-otter.d.caudra.net", false ; "https_page_directly")]
    #[test_case(Ingress::Connect, "https://quiet-otter.d.caudra.net", true ; "https_page_through_connect")]
    #[test_case(Ingress::Connect, "http://quiet-otter.d.caudra.net", false ; "plain_page_through_connect")]
    #[test_case(Ingress::Connect, "https://elsewhere.example", false ; "another_site_through_connect")]
    fn connect_pages_have_an_https_origin(ingress: Ingress, origin: &str, admitted: bool) {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, CONNECT_HOST.parse().unwrap());
        headers.insert(ORIGIN, origin.parse().unwrap());

        assert_eq!(
            same_origin(&Uri::default(), &headers, ingress, &[]),
            admitted
        );
    }

    /// HTTP/2 names the host in `:authority`, which hyper puts in the URI,
    /// and sends no Host field.
    #[test_case(Some(CONNECT_URI), &[], Some(CONNECT_HOST) ; "authority_alone")]
    #[test_case(None, &[CONNECT_HOST], Some(CONNECT_HOST) ; "host_field_alone")]
    #[test_case(Some(CONNECT_URI), &[CONNECT_HOST], Some(CONNECT_HOST) ; "both_agree")]
    #[test_case(Some(CONNECT_URI), &[LOCALHOST], None ; "both_differ")]
    #[test_case(None, &[CONNECT_HOST, CONNECT_HOST], None ; "two_host_fields")]
    #[test_case(None, &[], None ; "neither")]
    fn request_host_reads_the_authority_else_the_host_field(
        uri: Option<&str>,
        fields: &[&str],
        named: Option<&str>,
    ) {
        let uri = uri.map_or_else(Uri::default, |uri| uri.parse().unwrap());
        let mut headers = HeaderMap::new();
        for field in fields {
            headers.append(HOST, field.parse().unwrap());
        }

        assert_eq!(request_host(&uri, &headers), named);
    }

    /// A login code is offered to anyone on the internet once connect is
    /// on, so guessing one must stay out of reach whatever the rate limit.
    #[test]
    fn login_code_is_unguessable_from_the_internet() {
        let (_directory, auth) = auth();

        let code = auth.mint_login_code(Instant::now()).unwrap().code;

        assert!(URL_SAFE_NO_PAD.decode(&code.0).unwrap().len() >= INTERNET_CODE_BYTES);
    }

    #[test_case(true, &[CONNECT_INTERFACE, LAN_INTERFACE] ; "certified_comes_first")]
    #[test_case(false, &[LAN_INTERFACE] ; "waiting_is_left_out")]
    fn connect_link_signs_in_with_the_same_code(certified: bool, interfaces: &[&str]) {
        let code = LoginCode(random_token().unwrap());
        let lan = PairInterface {
            interface: LAN_INTERFACE.to_owned(),
            address: LAN_PAIR_ADDRESS.parse().unwrap(),
        };
        let connect = ConnectLink {
            host: CONNECT_HOST.to_owned(),
            certified,
        };

        let choices = code.pair_choices(&[lan], Some(&connect));

        let names: Vec<&str> = choices
            .iter()
            .map(|choice| choice.interface.as_str())
            .collect();
        assert_eq!(names, interfaces);
        if certified {
            assert_eq!(
                choices[0].url,
                format!("https://{CONNECT_HOST}{LOGIN_FRAGMENT}{}", code.0)
            );
            assert_eq!(choices[0].host(), CONNECT_HOST);
            assert!(!choices[0].is_loopback());
        }
    }

    /// A refused Host or Origin may name a connect address, whose secret
    /// label never reaches a log line.
    #[test]
    fn refused_hosts_and_origins_log_no_label() {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let server = TestServer::start();
        let label = Label::generate().unwrap();
        let address = label.address(CONNECT_HOST);

        let host = server.send(Method::GET, INFO_PATH, |request| {
            request.header(HOST, &address)
        });
        let origin = server.send_without_origin(Method::POST, LOGIN_CODE_PATH, |request| {
            request.header(ORIGIN, format!("{HTTPS_SCHEME}{address}"))
        });

        assert_eq!(host.status, StatusCode::MISDIRECTED_REQUEST);
        assert_eq!(origin.status, StatusCode::FORBIDDEN);
        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        for refusal in [UNKNOWN_HOST_REFUSED, FOREIGN_ORIGIN_REFUSED] {
            let line = logs.lines().find(|line| line.contains(refusal));
            assert!(
                line.is_some_and(|line| line.contains(REDACTED_LABEL)),
                "{logs}"
            );
        }
        assert!(!logs.contains(label.as_str()), "{logs}");
    }

    /// A hub that acts for no one reaches only the lists it reads on its
    /// own; acting for someone, it reaches the rest.
    #[test_case(Method::GET, projects::PROJECTS_PATH, projects::PROJECTS_PATH, None, StatusCode::OK ; "its_projects_list")]
    #[test_case(Method::GET, TERMINALS_PATH, TERMINALS_PATH, None, StatusCode::OK ; "its_terminals_list")]
    #[test_case(Method::GET, BROWSER_STATUS_PATH, BROWSER_STATUS, None, StatusCode::OK ; "its_browser_status")]
    #[test_case(Method::POST, TERMINALS_PATH, TERMINALS_PATH, None, StatusCode::FORBIDDEN ; "opening_a_terminal_for_no_one")]
    #[test_case(Method::GET, TERMINAL_TICKET_PATH, TERMINAL_TICKET, None, StatusCode::FORBIDDEN ; "another_read_for_no_one")]
    #[test_case(Method::POST, TERMINALS_PATH, TERMINALS_PATH, Some(Acting::Cli), StatusCode::OK ; "opening_a_terminal_for_someone")]
    fn a_hub_acting_for_no_one_reaches_only_its_own_reads(
        method: Method,
        route: &str,
        path: &str,
        on_behalf_of: Option<Acting>,
        expected: StatusCode,
    ) {
        let router = Router::new()
            .route(route, any(|| async { StatusCode::OK }))
            .route_layer(middleware::from_fn(require_principal));
        let caller = Caller {
            principal: Some(Principal::Hub(HubCaller {
                hub: LABEL.to_owned(),
                on_behalf_of,
            })),
            same_origin: true,
            session: None,
        };
        let request = Request::builder()
            .method(method)
            .uri(path)
            .extension(caller)
            .body(Body::empty())
            .unwrap();

        let reply = future::block_on(TowerToHyperService::new(router).call(request)).unwrap();

        assert_eq!(reply.status(), expected);
    }

    fn hub_acting(on_behalf_of: Option<Acting>) -> Principal {
        Principal::Hub(HubCaller {
            hub: LABEL.to_owned(),
            on_behalf_of,
        })
    }

    /// Only the command line, its own or a hub's over the link, reaches a command-line route
    /// that a hub may call.
    #[test_case(Principal::Cli, StatusCode::OK ; "the_command_line")]
    #[test_case(hub_acting(Some(Acting::Cli)), StatusCode::OK ; "a_hub_for_its_command_line")]
    #[test_case(hub_acting(Some(Acting::Device { id: ANY_ID.to_owned() })), StatusCode::FORBIDDEN ; "a_hub_for_a_device")]
    #[test_case(hub_acting(Some(Acting::Local { instance: random_id().unwrap() })), StatusCode::FORBIDDEN ; "a_hub_for_a_local_process")]
    #[test_case(hub_acting(None), StatusCode::FORBIDDEN ; "a_hub_for_no_one")]
    #[test_case(Principal::Device(DeviceId::try_from(ANY_ID.to_owned()).unwrap()), StatusCode::FORBIDDEN ; "a_device")]
    fn a_command_line_route_a_hub_may_call(principal: Principal, expected: StatusCode) {
        let router = Router::new()
            .route(TERMINALS_PATH, any(|| async { StatusCode::OK }))
            .route_layer(middleware::from_fn(require_command_line));
        let request = Request::builder()
            .method(Method::POST)
            .uri(TERMINALS_PATH)
            .extension(principal)
            .body(Body::empty())
            .unwrap();

        let reply = future::block_on(TowerToHyperService::new(router).call(request)).unwrap();

        assert_eq!(reply.status(), expected);
    }
}
