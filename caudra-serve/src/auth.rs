use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::header::{AUTHORIZATION, HOST, WWW_AUTHENTICATE};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::ServeError;
use crate::instance::ServerUrl;
use crate::routes::AppState;
use crate::terminal::TerminalId;

const UNAUTHORIZED: &str = "Unauthorized: open the link `caudra serve` prints, or send the secret in serve.json as a bearer token\n";
const LOGIN_REFUSED: &str =
    "This sign-in link was used already or has expired. Run `caudra serve` for a fresh one.\n";
const CLI_ONLY: &str = "Only the command line may do this, with the secret in serve.json\n";
const NOT_LOOPBACK_HOST: &str = "This server answers only to localhost and loopback addresses\n";
const NO_RANDOM: &str = "No secure random source\n";
const NOT_A_LOGIN_CODE: &str = "not a login code this version of Caudra mints";
const NOT_A_SECRET: &str = "not a server secret this version of Caudra writes";
const TOKEN_BYTES: usize = 32;
const SHA256_BYTES: usize = 32;
const BEARER_SCHEME: &str = "Bearer";
/// RFC 6750 allows more, but every client sends one space, and a request
/// that sends another form gets the same 401 as a wrong token.
const BEARER_SEPARATOR: char = ' ';
/// The name of this machine's loopback address. The Host check admits it on
/// any port and on the socket.
pub const LOCALHOST: &str = "localhost";
/// What precedes the login code in the URL a person opens.
pub const LOGIN_FRAGMENT: &str = "/#code=";
const LOGIN_CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// A page asks for a ticket right before it opens its socket.
pub(crate) const TICKET_LIFETIME: Duration = Duration::from_secs(30);
/// A terminal's page asks for its ticket once the terminal started.
pub(crate) const TERMINAL_TICKET_LIFETIME: Duration = Duration::from_secs(60);

type Fingerprint = [u8; SHA256_BYTES];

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
}

impl fmt::Debug for LoginCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LoginCode(..)")
    }
}

/// What a signed-in browser sends as its bearer token instead of the secret.
#[derive(Serialize)]
#[serde(transparent)]
pub(crate) struct DeviceToken(String);

/// Opens one WebSocket, once, within [`TICKET_LIFETIME`] of being minted,
/// because a browser cannot send a bearer token when it opens one.
#[derive(Serialize)]
#[serde(transparent)]
pub(crate) struct Ticket(String);

impl fmt::Debug for Ticket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Ticket(..)")
    }
}

/// Random codes that each work once before they expire, each for what it
/// was minted for, kept only as fingerprints.
struct OneTimeCodes<T = ()> {
    lifetime: Duration,
    expiries: HashMap<Fingerprint, (Instant, T)>,
}

impl<T: PartialEq> OneTimeCodes<T> {
    fn new(lifetime: Duration) -> Self {
        Self {
            lifetime,
            expiries: HashMap::new(),
        }
    }

    fn mint(&mut self, now: Instant, purpose: T) -> Result<String, ServeError> {
        self.expiries.retain(|_, (expiry, _)| now < *expiry);
        let code = random_token()?;
        self.expiries
            .insert(fingerprint(&code), (now + self.lifetime, purpose));
        Ok(code)
    }

    /// Spends `code` whatever it was minted for, so a code offered for the
    /// wrong purpose works nowhere after.
    fn redeem(&mut self, code: &str, now: Instant, purpose: &T) -> bool {
        self.expiries
            .remove(&fingerprint(code))
            .is_some_and(|(expiry, minted_for)| now < expiry && minted_for == *purpose)
    }
}

struct SignIn {
    login_codes: OneTimeCodes,
    devices: HashSet<Fingerprint>,
    tickets: OneTimeCodes,
    terminal_tickets: OneTimeCodes<TerminalId>,
}

/// Who sent a request to `/api`. A browser may read, but only the command
/// line may sign in another browser or stop the server.
#[derive(Clone, PartialEq)]
pub(crate) enum Principal {
    Cli,
    Device,
}

/// Who may call `/api`: the command line with the secret, or a browser with
/// the device token it got for a login code. No cookie is ever set, because a
/// browser sends the cookies of a host to every port on it.
pub(crate) struct Auth {
    secret: Secret,
    sign_in: Mutex<SignIn>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LoginRefusal {
    Unknown,
    NoRandom,
}

impl IntoResponse for LoginRefusal {
    fn into_response(self) -> Response {
        match self {
            Self::Unknown => (StatusCode::UNAUTHORIZED, LOGIN_REFUSED),
            Self::NoRandom => (StatusCode::INTERNAL_SERVER_ERROR, NO_RANDOM),
        }
        .into_response()
    }
}

impl Auth {
    pub(crate) fn new(secret: Secret) -> Self {
        Self {
            secret,
            sign_in: Mutex::new(SignIn {
                login_codes: OneTimeCodes::new(LOGIN_CODE_LIFETIME),
                devices: HashSet::new(),
                tickets: OneTimeCodes::new(TICKET_LIFETIME),
                terminal_tickets: OneTimeCodes::new(TERMINAL_TICKET_LIFETIME),
            }),
        }
    }

    pub(crate) fn secret(&self) -> &Secret {
        &self.secret
    }

    pub(crate) fn mint_login_code(&self, now: Instant) -> Result<LoginCode, ServeError> {
        self.sign_in().login_codes.mint(now, ()).map(LoginCode)
    }

    pub(crate) fn redeem(&self, code: &str, now: Instant) -> Result<DeviceToken, LoginRefusal> {
        let mut sign_in = self.sign_in();
        if !sign_in.login_codes.redeem(code, now, &()) {
            tracing::debug!("refused an unknown or expired login code");
            return Err(LoginRefusal::Unknown);
        }
        let token = random_token().map_err(|error| {
            tracing::error!(%error, "no device token for a redeemed login code");
            LoginRefusal::NoRandom
        })?;
        sign_in.devices.insert(fingerprint(&token));
        Ok(DeviceToken(token))
    }

    pub(crate) fn mint_ticket(&self, now: Instant) -> Result<Ticket, ServeError> {
        self.sign_in().tickets.mint(now, ()).map(Ticket)
    }

    pub(crate) fn redeem_ticket(&self, ticket: &str, now: Instant) -> bool {
        self.sign_in().tickets.redeem(ticket, now, &())
    }

    /// A ticket that opens a socket to terminal `id` alone.
    pub(crate) fn mint_terminal_ticket(
        &self,
        id: TerminalId,
        now: Instant,
    ) -> Result<Ticket, ServeError> {
        self.sign_in().terminal_tickets.mint(now, id).map(Ticket)
    }

    pub(crate) fn redeem_terminal_ticket(
        &self,
        ticket: &str,
        id: TerminalId,
        now: Instant,
    ) -> bool {
        self.sign_in().terminal_tickets.redeem(ticket, now, &id)
    }

    fn principal(&self, headers: &HeaderMap) -> Option<Principal> {
        headers
            .get_all(AUTHORIZATION)
            .iter()
            .filter_map(|value| bearer_token(value.to_str().ok()?))
            .find_map(|token| {
                if self.secret.admits(token) {
                    Some(Principal::Cli)
                } else {
                    self.sign_in()
                        .devices
                        .contains(&fingerprint(token))
                        .then_some(Principal::Device)
                }
            })
    }

    fn sign_in(&self) -> MutexGuard<'_, SignIn> {
        self.sign_in.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn random_token() -> Result<String, ServeError> {
    let mut bytes = [0; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(ServeError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Whether `text` is what [`random_token`] returns: the base64url encoding
/// of exactly that many bytes.
fn is_token(text: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(text)
        .is_ok_and(|bytes| bytes.len() == TOKEN_BYTES)
}

fn fingerprint(token: &str) -> Fingerprint {
    Sha256::digest(token.as_bytes()).into()
}

fn bearer_token(authorization: &str) -> Option<&str> {
    let (scheme, separated) = authorization.split_at_checked(BEARER_SCHEME.len())?;
    scheme
        .eq_ignore_ascii_case(BEARER_SCHEME)
        .then_some(separated)?
        .strip_prefix(BEARER_SEPARATOR)
}

/// A page on another site that a DNS name resolves to this machine reaches
/// the server under that name, so only `localhost` and loopback addresses
/// get an answer. Any port passes, for a tunnel such as `ssh -L` that
/// forwards from another one.
fn is_loopback_host(host: &str) -> bool {
    let (loopback, port) = match host.strip_prefix('[') {
        Some(bracketed) => {
            let Some((address, port)) = bracketed.split_once(']') else {
                return false;
            };
            (
                address.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()),
                port,
            )
        }
        None => {
            let (name, port) = host.split_at(host.find(':').unwrap_or(host.len()));
            (
                name.eq_ignore_ascii_case(LOCALHOST)
                    || name.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()),
                port,
            )
        }
    };
    loopback
        && (port.is_empty()
            || port.strip_prefix(':').is_some_and(|digits| {
                digits.bytes().all(|byte| byte.is_ascii_digit()) && digits.parse::<u16>().is_ok()
            }))
}

/// A request with two Host fields could name loopback in the one this check
/// reads and another host in the one a proxy or handler reads.
pub(crate) async fn require_loopback_host(request: Request, next: Next) -> Response {
    let mut hosts = request.headers().get_all(HOST).iter();
    let host = hosts.next();
    if hosts.next().is_none()
        && host
            .and_then(|host| host.to_str().ok())
            .is_some_and(is_loopback_host)
    {
        return next.run(request).await;
    }
    tracing::debug!(?host, "refused a request for a host other than loopback");
    (StatusCode::MISDIRECTED_REQUEST, NOT_LOOPBACK_HOST).into_response()
}

pub(crate) async fn require_credential(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(principal) = state.auth.principal(request.headers()) else {
        tracing::debug!(
            path = request.uri().path(),
            "refused a request without a credential"
        );
        return (
            StatusCode::UNAUTHORIZED,
            [(WWW_AUTHENTICATE, BEARER_SCHEME)],
            UNAUTHORIZED,
        )
            .into_response();
    };
    request.extensions_mut().insert(principal);
    next.run(request).await
}

pub(crate) async fn require_cli(request: Request, next: Next) -> Response {
    if request.extensions().get::<Principal>() == Some(&Principal::Cli) {
        return next.run(request).await;
    }
    tracing::debug!(
        path = request.uri().path(),
        "refused a browser a command-line route"
    );
    (StatusCode::FORBIDDEN, CLI_ONLY).into_response()
}

#[cfg(test)]
mod tests {
    use http::header::{AUTHORIZATION, COOKIE, HOST, SET_COOKIE};
    use http::{HeaderName, Method, StatusCode};
    use test_case::test_case;

    use super::*;
    use crate::acp_socket::TICKET_PATH;
    use crate::projects::{self, PROJECT_WORKTREES_PATH, WORKTREE_PATH};
    use crate::routes::{INFO_PATH, LOGIN_CODE_PATH, SHUTDOWN_PATH};
    use crate::sessions::{HELD_PATH, PROJECTS_PATH, SEARCH_PATH, search_path};
    use crate::test_server::{PAGE_PATH, TestServer};

    const WRONG_TOKEN: &str = "not-a-credential";
    const SEARCHED_WORD: &str = "deploy";
    const ID_SEGMENT: &str = "{id}";
    const ANY_ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const LOWERCASE_SCHEME: &str = "bearer";
    const COOKIE_NAME: &str = "caudra_serve";
    const ONE_SECOND: Duration = Duration::from_secs(1);
    const WRONG_CODE_FLOOD: usize = 1000;
    const TERMINAL: TerminalId = TerminalId::new(1);
    const OTHER_TERMINAL: TerminalId = TerminalId::new(2);

    enum Credential {
        Missing,
        WrongBearer,
        Secret,
        LowercaseScheme,
        TwoSpaces,
        DeviceToken,
        SecretInCookie,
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

    #[test_case(Credential::Missing, None ; "missing_token")]
    #[test_case(Credential::WrongBearer, None ; "wrong_token")]
    #[test_case(Credential::Secret, Some(Principal::Cli) ; "server_secret")]
    #[test_case(Credential::LowercaseScheme, Some(Principal::Cli) ; "lowercase_bearer_scheme")]
    #[test_case(Credential::TwoSpaces, None ; "more_than_one_space_after_the_scheme")]
    #[test_case(Credential::DeviceToken, Some(Principal::Device) ; "device_token")]
    #[test_case(Credential::SecretInCookie, None ; "cookie_is_never_a_credential")]
    fn api_answers_by_who_asks(credential: Credential, principal: Option<Principal>) {
        let server = TestServer::start();
        let header = header(&credential, &server);
        let search = search_path(SEARCHED_WORD, None);

        for (method, path, browsers_may) in [
            (Method::GET, INFO_PATH, true),
            (Method::GET, &search, true),
            (Method::GET, HELD_PATH, true),
            (Method::GET, PROJECTS_PATH, true),
            (Method::POST, LOGIN_CODE_PATH, false),
            (Method::POST, SHUTDOWN_PATH, false),
        ] {
            let reply = server.send(method, path, |request| match &header {
                Some((name, value)) => request.header(name, value),
                None => request,
            });
            match &principal {
                None => {
                    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
                    assert_eq!(reply.body, UNAUTHORIZED);
                }
                Some(Principal::Device) if !browsers_may => {
                    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
                    assert_eq!(reply.body, CLI_ONLY);
                }
                Some(_) => assert!(reply.status.is_success(), "{path}: {}", reply.status),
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

        for (method, path) in [
            (Method::GET, INFO_PATH),
            (Method::POST, TICKET_PATH),
            (Method::GET, SEARCH_PATH),
            (Method::GET, HELD_PATH),
            (Method::GET, PROJECTS_PATH),
            (Method::GET, projects::PROJECTS_PATH),
            (Method::POST, projects::PROJECTS_PATH),
            (Method::GET, PROJECT_WORKTREES_PATH),
            (Method::POST, PROJECT_WORKTREES_PATH),
            (Method::DELETE, WORKTREE_PATH),
            (Method::POST, LOGIN_CODE_PATH),
            (Method::POST, SHUTDOWN_PATH),
        ] {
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
        let auth = Auth::new(Secret::generate().unwrap());
        let code = auth.mint_login_code(minted).unwrap();

        assert_eq!(auth.redeem(&code.0, minted + age).is_ok(), admitted);
    }

    #[test_case(Duration::ZERO, true ; "fresh")]
    #[test_case(TICKET_LIFETIME - ONE_SECOND, true ; "about_to_expire")]
    #[test_case(TICKET_LIFETIME, false ; "expired")]
    fn ticket_works_until_it_expires(age: Duration, admitted: bool) {
        let minted = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let ticket = auth.mint_ticket(minted).unwrap();

        assert_eq!(auth.redeem_ticket(&ticket.0, minted + age), admitted);
    }

    #[test]
    fn ticket_works_once() {
        let now = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let ticket = auth.mint_ticket(now).unwrap();

        assert!(auth.redeem_ticket(&ticket.0, now));
        assert!(!auth.redeem_ticket(&ticket.0, now));
    }

    #[test_case(Duration::ZERO, true ; "fresh")]
    #[test_case(TERMINAL_TICKET_LIFETIME - ONE_SECOND, true ; "about_to_expire")]
    #[test_case(TERMINAL_TICKET_LIFETIME, false ; "expired")]
    fn terminal_ticket_works_until_it_expires(age: Duration, admitted: bool) {
        let minted = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let ticket = auth.mint_terminal_ticket(TERMINAL, minted).unwrap();

        assert_eq!(
            auth.redeem_terminal_ticket(&ticket.0, TERMINAL, minted + age),
            admitted
        );
    }

    #[test]
    fn terminal_ticket_opens_its_own_terminal_once() {
        let now = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let ticket = auth.mint_terminal_ticket(TERMINAL, now).unwrap();

        assert!(auth.redeem_terminal_ticket(&ticket.0, TERMINAL, now));
        assert!(!auth.redeem_terminal_ticket(&ticket.0, TERMINAL, now));
    }

    #[test]
    fn terminal_ticket_offered_for_another_terminal_is_spent() {
        let now = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let ticket = auth.mint_terminal_ticket(TERMINAL, now).unwrap();

        assert!(!auth.redeem_terminal_ticket(&ticket.0, OTHER_TERMINAL, now));
        assert!(!auth.redeem_terminal_ticket(&ticket.0, TERMINAL, now));
    }

    #[test]
    fn chat_and_terminal_tickets_never_stand_in_for_each_other() {
        let now = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let chat = auth.mint_ticket(now).unwrap();
        let terminal = auth.mint_terminal_ticket(TERMINAL, now).unwrap();

        assert!(!auth.redeem_terminal_ticket(&chat.0, TERMINAL, now));
        assert!(!auth.redeem_ticket(&terminal.0, now));
    }

    #[test]
    fn login_code_is_never_a_ticket() {
        let now = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let code = auth.mint_login_code(now).unwrap();

        assert!(!auth.redeem_ticket(&code.0, now));
    }

    #[test]
    fn wrong_codes_never_hold_up_a_real_one() {
        let now = Instant::now();
        let auth = Auth::new(Secret::generate().unwrap());
        let code = auth.mint_login_code(now).unwrap();

        for _ in 0..WRONG_CODE_FLOOD {
            assert_eq!(
                auth.redeem(WRONG_TOKEN, now).err(),
                Some(LoginRefusal::Unknown)
            );
        }

        assert!(auth.redeem(&code.0, now).is_ok());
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
    fn only_loopback_hosts_get_an_answer(host: &str, answered: bool) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, PAGE_PATH, |request| request.header(HOST, host));

        if answered {
            assert_eq!(reply.status, StatusCode::OK);
        } else {
            assert_eq!(reply.status, StatusCode::MISDIRECTED_REQUEST);
            assert_eq!(reply.body, NOT_LOOPBACK_HOST);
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
        assert_eq!(reply.body, NOT_LOOPBACK_HOST);
    }

    #[test_case("" ; "empty")]
    #[test_case("AAAA" ; "too_short")]
    #[test_case("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" ; "too_long")]
    #[test_case("+/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" ; "other_alphabet")]
    #[test_case("\u{1b}[2JAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" ; "escape_sequence")]
    fn secret_is_only_what_a_server_writes(text: &str) {
        assert_eq!(Secret::try_from(text.to_owned()).err(), Some(NOT_A_SECRET));
    }
}
