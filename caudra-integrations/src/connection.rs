//! A saved connection, resolved for one call: the host it was made for, its
//! credential, and the HTTP machinery shared by every connection.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::IntegrationError;
use crate::cache::{Cache, CacheKey};
use crate::cutoff::Cutoff;
use crate::limits::{Limits, MAX_IN_FLIGHT, Permit};
use crate::transport::{ApiBase, Method, Request, Response, StreamResponse, Transport};

const PORT_SEPARATOR: char = ':';
/// Left out of a host, as a URL leaves it out, so one server has one name.
const HTTPS_PORT: u16 = 443;
const LABEL_SEPARATOR: char = '.';
const LABEL_HYPHEN: char = '-';
const MAX_HOST_BYTES: usize = 253;
const MAX_LABEL_BYTES: usize = 63;
const LOCATION: &str = "location";
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
const MAX_REDIRECTS: usize = 3;
const REDACTED: &str = "Secret(redacted)";
const INVALID_HOST: &str =
    "Host must be a bare host name such as github.com, optionally with a :port";
const NO_LOCATION: &str = "The service redirected without saying where";
const REDIRECTED_AWAY: &str = "The service redirected to another host";
const TOO_MANY_REDIRECTS: &str = "The service redirected too many times";
pub const NOT_FOLLOWED: &str = "The service redirected the request, as it does when a repository \
     has moved. The limits on repositories allow only requests that name the current path";
const HTTPS: &str = "https";
const INSECURE: &str = "Media must come over HTTPS from a URL without a user name";
const CREDENTIAL_ELSEWHERE: &str = "A credential goes only to the connection's own host";
pub const LEFT_THE_API: &str = "The service redirected outside the connection's API";
const FRESH_FOR: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// Fields the user pasted, kept in an owner-only file.
    Token,
    /// This machine's own command-line login, asked for on demand and never
    /// saved.
    Cli,
}

/// A value that must never be shown: its `Debug` is redacted and it cannot be
/// serialized, so it cannot reach a log or a reply.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

/// The credential fields of a connection, by the field ids its descriptor
/// asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credential(BTreeMap<String, Secret>);

impl Credential {
    pub fn new(fields: BTreeMap<String, Secret>) -> Self {
        Self(fields)
    }

    pub fn field(&self, id: &str) -> Option<&Secret> {
        self.0.get(id)
    }

    pub fn fields(&self) -> impl Iterator<Item = (&str, &Secret)> {
        self.0.iter().map(|(id, value)| (id.as_str(), value))
    }
}

/// A host as a connection names it: lowercase, a bare DNS name with an
/// optional port, and nothing else, so it can only ever form the authority of
/// a URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Host(String);

impl Host {
    pub fn parse(raw: &str) -> Result<Self, IntegrationError> {
        let host = raw.to_ascii_lowercase();
        let (name, port) = match host.split_once(PORT_SEPARATOR) {
            Some((name, port)) => (name, Some(port)),
            None => (host.as_str(), None),
        };
        let port = match port {
            None => None,
            Some(port) => match port
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| port.parse::<u16>().ok())
                .flatten()
            {
                Some(port) if port != 0 => (port != HTTPS_PORT).then_some(port),
                _ => return Err(IntegrationError::Invalid(INVALID_HOST.to_owned())),
            },
        };
        let name_valid = !name.is_empty()
            && name.len() <= MAX_HOST_BYTES
            && name.split(LABEL_SEPARATOR).all(|label| {
                !label.is_empty()
                    && label.len() <= MAX_LABEL_BYTES
                    && !label.starts_with(LABEL_HYPHEN)
                    && !label.ends_with(LABEL_HYPHEN)
                    && label
                        .chars()
                        .all(|char| char.is_ascii_alphanumeric() || char == LABEL_HYPHEN)
            });
        if name_valid {
            Ok(Self(match port {
                Some(port) => format!("{name}{PORT_SEPARATOR}{port}"),
                None => name.to_owned(),
            }))
        } else {
            Err(IntegrationError::Invalid(INVALID_HOST.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Host {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What every connection sends through: the transport, the answers kept for
/// revalidation, and each connection's request budget.
#[derive(Clone)]
pub struct Http {
    transport: Arc<dyn Transport>,
    cache: Arc<Cache>,
    limits: Arc<Limits>,
}

impl Http {
    pub fn new(transport: Arc<dyn Transport>, cache: Cache, limits: Limits) -> Self {
        Self {
            transport,
            cache: Arc::new(cache),
            limits: Arc::new(limits),
        }
    }

    /// With the default cache and limits.
    pub fn standard(transport: Arc<dyn Transport>) -> Self {
        Self::new(transport, Cache::default(), Limits::default())
    }

    /// Drops what was kept for connection `id`, once it is gone or replaced.
    pub fn forget(&self, id: &str) {
        self.cache.forget(id);
        self.limits.forget(id);
    }
}

/// How a service asks its connections to send: how many requests each may
/// have in flight at once, and how long a kept answer is used without asking
/// again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestPolicy {
    pub max_in_flight: usize,
    pub fresh_for: Duration,
}

impl RequestPolicy {
    pub const DEFAULT: Self = Self {
        max_in_flight: MAX_IN_FLIGHT,
        fresh_for: FRESH_FOR,
    };
}

pub struct Connection {
    id: String,
    host: Host,
    credential: Credential,
    http: Http,
    policy: RequestPolicy,
    /// Set for an app's call, which sends nothing past it and never uses kept answers.
    cutoff: Option<Arc<Cutoff>>,
    follows_redirects: bool,
}

impl Connection {
    pub fn new(
        id: String,
        host: Host,
        credential: Credential,
        http: Http,
        policy: RequestPolicy,
    ) -> Self {
        Self {
            id,
            host,
            credential,
            http,
            policy,
            cutoff: None,
            follows_redirects: true,
        }
    }

    /// This connection for an app's call: it sends nothing once `cutoff` passes, never
    /// answers from, or keeps, an answer another call got, and only follows a redirect when
    /// it `follows_redirects`.
    pub(crate) fn for_app(self, cutoff: Arc<Cutoff>, follows_redirects: bool) -> Self {
        Self {
            cutoff: Some(cutoff),
            follows_redirects,
            ..self
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn credential(&self) -> &Credential {
        &self.credential
    }

    /// Drops every answer kept for this connection, once a write may have
    /// changed what they say.
    pub fn forget_answers(&self) {
        self.http.cache.forget(&self.id);
    }

    /// Sends `request`, answering a read from what was kept while it is
    /// fresh, revalidating it by ETag once stale, and following a redirect
    /// only on the same origin. Any status comes back as an answer except a
    /// rate limit, which pauses the connection.
    pub fn send(&self, request: Request) -> Result<Response, IntegrationError> {
        self.send_within(request, None)
    }

    /// Sends `request` as [`Connection::send`] does, refusing every hop, the first included,
    /// whose URL leaves `api`.
    pub(crate) fn send_under(
        &self,
        request: Request,
        api: &ApiBase,
    ) -> Result<Response, IntegrationError> {
        self.send_within(request, Some(api))
    }

    fn send_within(
        &self,
        mut request: Request,
        api: Option<&ApiBase>,
    ) -> Result<Response, IntegrationError> {
        for _ in 0..=MAX_REDIRECTS {
            if api.is_some_and(|api| !api.admits(&request.url)) {
                return Err(IntegrationError::Failed(LEFT_THE_API.to_owned()));
            }
            let response = self.exchange(&mut request)?;
            let Some(location) = redirect(&request, &response)? else {
                return Ok(response);
            };
            if !self.follows_redirects {
                return Err(IntegrationError::Failed(NOT_FOLLOWED.to_owned()));
            }
            request.url = location;
        }
        Err(IntegrationError::Failed(TOO_MANY_REDIRECTS.to_owned()))
    }

    /// Streams `request`, following up to three redirects to anywhere over
    /// HTTPS. Its credential goes to the connection's own host on the first
    /// hop alone, never to where a redirect leads, even on the same host.
    pub fn stream(&self, request: Request) -> Result<StreamResponse, IntegrationError> {
        if request.authorization.is_some() && !self.is_own(&request.url) {
            return Err(IntegrationError::Invalid(CREDENTIAL_ELSEWHERE.to_owned()));
        }
        self.follow(request)
    }

    /// Streams `request` under `api`, the root of this connection's own API,
    /// which a service such as github.com serves from another host. Its
    /// credential goes there on the first hop alone, as with
    /// [`Connection::stream`].
    pub fn stream_api(
        &self,
        request: Request,
        api: &ApiBase,
    ) -> Result<StreamResponse, IntegrationError> {
        if !api.admits(&request.url) {
            return Err(IntegrationError::Invalid(CREDENTIAL_ELSEWHERE.to_owned()));
        }
        self.follow(request)
    }

    fn follow(&self, mut request: Request) -> Result<StreamResponse, IntegrationError> {
        for _ in 0..=MAX_REDIRECTS {
            let url = &request.url;
            if url.scheme() != HTTPS || !url.username().is_empty() || url.password().is_some() {
                return Err(IntegrationError::Invalid(INSECURE.to_owned()));
            }
            let response = {
                let _permit = self.admit()?;
                self.claim()?;
                self.http.transport.stream(&request)?
            };
            if !REDIRECTS.contains(&response.status) {
                return Ok(response);
            }
            request.url = response
                .header(LOCATION)
                .and_then(|location| request.url.join(location).ok())
                .ok_or_else(|| IntegrationError::Failed(NO_LOCATION.to_owned()))?;
            request.authorization = None;
        }
        Err(IntegrationError::Failed(TOO_MANY_REDIRECTS.to_owned()))
    }

    fn admit(&self) -> Result<Permit<'_>, IntegrationError> {
        self.http
            .limits
            .admit(&self.id, self.policy.max_in_flight, self.cutoff.as_deref())
    }

    /// Refuses once the cutoff of an app's call passed.
    fn claim(&self) -> Result<(), IntegrationError> {
        self.cutoff.as_ref().map_or(Ok(()), |cutoff| cutoff.claim())
    }

    /// Whether `url` names this connection's host and port.
    fn is_own(&self, url: &Url) -> bool {
        let authority = match url.port() {
            Some(port) => format!(
                "{}{PORT_SEPARATOR}{port}",
                url.host_str().unwrap_or_default()
            ),
            None => url.host_str().unwrap_or_default().to_owned(),
        };
        authority == self.host.as_str()
    }

    fn exchange(&self, request: &mut Request) -> Result<Response, IntegrationError> {
        let key =
            (request.cacheable && self.cutoff.is_none()).then(|| CacheKey::new(&self.id, request));
        let kept = key
            .as_ref()
            .and_then(|key| self.http.cache.get(key, self.policy.fresh_for));
        if let Some(kept) = &kept
            && kept.fresh
        {
            return Ok(kept.response.clone());
        }
        request.if_none_match = kept.as_ref().and_then(|kept| kept.etag.clone());
        let response = {
            let _permit = self.admit()?;
            self.claim()?;
            self.http.transport.send(request)?
        };
        self.http.limits.observe(&self.id, &response)?;
        match (key, kept) {
            (Some(key), Some(kept)) if response.is_not_modified() => {
                self.http.cache.refresh(&key);
                Ok(kept.response)
            }
            (Some(key), _) if response.is_success() => {
                self.http.cache.put(key, &response);
                Ok(response)
            }
            _ => Ok(response),
        }
    }
}

fn redirect(request: &Request, response: &Response) -> Result<Option<Url>, IntegrationError> {
    if !REDIRECTS.contains(&response.status) {
        return Ok(None);
    }
    let location = response
        .header(LOCATION)
        .and_then(|location| request.url.join(location).ok())
        .ok_or_else(|| IntegrationError::Failed(NO_LOCATION.to_owned()))?;
    if request.method != Method::Get || location.origin() != request.url.origin() {
        return Err(IntegrationError::Failed(REDIRECTED_AWAY.to_owned()));
    }
    Ok(Some(location))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::Instant;

    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::cutoff::CUT_OFF;
    use crate::testing::Fake;
    use crate::transport::TransportError;

    const TOKEN: &str = "ghp_canary4711";
    const TOKEN_FIELD: &str = "token";
    const CONNECTION_ID: &str = "connection";
    const HOST: &str = "code.example";
    const USER_URL: &str = "https://code.example/user";
    const JSON: &str = "application/json";
    const LATER: Duration = Duration::from_secs(60);

    /// Holds every request until the test releases it, saying when one
    /// arrived.
    struct Held {
        entered: Sender<()>,
        release: Mutex<Receiver<()>>,
    }

    impl Transport for Held {
        fn send(&self, _request: &Request) -> Result<Response, TransportError> {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            Ok(Response::ok(Vec::new(), Vec::new()))
        }
    }

    fn user() -> Request {
        Request::get(Url::parse(USER_URL).unwrap(), JSON)
    }

    #[test_case(1; "one")]
    #[test_case(2; "two")]
    fn a_connection_has_only_its_policys_cap_in_flight(max_in_flight: usize) {
        let (entered, arrivals) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let held = Held {
            entered,
            release: Mutex::new(released),
        };
        let connection = Connection::new(
            CONNECTION_ID.to_owned(),
            Host::parse(HOST).unwrap(),
            Credential::default(),
            Http::new(
                Arc::new(held),
                Cache::default(),
                Limits::new(Duration::ZERO),
            ),
            RequestPolicy {
                max_in_flight,
                ..RequestPolicy::DEFAULT
            },
        );

        let past_the_cap = thread::scope(|scope| {
            let running: Vec<_> = (0..max_in_flight)
                .map(|_| scope.spawn(|| connection.send(user())))
                .collect();
            for _ in 0..max_in_flight {
                arrivals.recv().unwrap();
            }
            let past_the_cap = connection.send(user());
            for _ in 0..max_in_flight {
                release.send(()).unwrap();
            }
            for request in running {
                assert!(request.join().unwrap().is_ok());
            }
            past_the_cap
        });

        assert!(matches!(
            past_the_cap,
            Err(IntegrationError::Unreachable(_))
        ));
    }

    fn app_connection(fake: &Arc<Fake>, cutoff: Cutoff) -> Connection {
        Connection::new(
            CONNECTION_ID.to_owned(),
            Host::parse(HOST).unwrap(),
            Credential::default(),
            Http::standard(Arc::clone(fake) as Arc<dyn Transport>),
            RequestPolicy {
                max_in_flight: 1,
                ..RequestPolicy::DEFAULT
            },
        )
        .for_app(Arc::new(cutoff), true)
    }

    #[test]
    fn an_app_call_whose_deadline_passes_while_it_waits_for_a_slot_sends_nothing() {
        let fake = Arc::new(Fake::default());
        let connection = app_connection(&fake, Cutoff::new(Instant::now()));
        let _held = connection
            .http
            .limits
            .admit(CONNECTION_ID, 1, None)
            .unwrap();

        let refused = connection.send(user());

        assert_eq!(
            refused.err(),
            Some(IntegrationError::Unreachable(CUT_OFF.to_owned()))
        );
        assert!(fake.sent().is_empty());
    }

    #[test]
    fn an_app_call_never_answers_from_kept_reads() {
        let fake = Arc::new(Fake::default());
        fake.json(USER_URL, &json!({}));
        let connection = app_connection(&fake, Cutoff::new(Instant::now() + LATER));

        connection.send(user()).unwrap();
        connection.send(user()).unwrap();

        assert_eq!(fake.sent().len(), 2);
    }

    #[test_case("github.com", Some("github.com"); "plain")]
    #[test_case("GitHub.COM", Some("github.com"); "lowercased")]
    #[test_case("ghe.example.com:8443", Some("ghe.example.com:8443"); "with_port")]
    #[test_case("codeberg.org:443", Some("codeberg.org"); "default_port_dropped")]
    #[test_case("codeberg.org:0443", Some("codeberg.org"); "padded_default_port_dropped")]
    #[test_case("ghe.example.com:08443", Some("ghe.example.com:8443"); "padded_port")]
    #[test_case("localhost", Some("localhost"); "single_label")]
    #[test_case("", None; "empty")]
    #[test_case("github.com/evil", None; "path")]
    #[test_case("user@github.com", None; "userinfo")]
    #[test_case("github.com?x=1", None; "query")]
    #[test_case("https://github.com", None; "scheme")]
    #[test_case("github.com:0", None; "port_zero")]
    #[test_case("github.com:99999", None; "port_too_large")]
    #[test_case("github.com:", None; "empty_port")]
    #[test_case("-github.com", None; "leading_hyphen")]
    #[test_case("github..com", None; "empty_label")]
    #[test_case("git hub.com", None; "space")]
    #[test_case("[::1]", None; "ipv6_literal")]
    fn only_a_bare_host_parses(raw: &str, parsed: Option<&str>) {
        assert_eq!(Host::parse(raw).ok().as_ref().map(Host::as_str), parsed);
    }

    #[test]
    fn a_credential_never_shows_its_value() {
        let credential = Credential::new(BTreeMap::from([(
            TOKEN_FIELD.to_owned(),
            Secret::new(TOKEN.to_owned()),
        )]));

        let shown = format!("{credential:?}");

        assert!(!shown.contains(TOKEN), "{shown}");
    }
}
