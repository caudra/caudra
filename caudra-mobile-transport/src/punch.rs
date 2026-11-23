//! Hole punching toward a connect host past the relay: the app asks the
//! server for a punch round over the QUIC connection its sockets share,
//! which runs through the relay, so the server punches toward the mapping
//! the app's NAT gave that connection's socket. The app then punches from
//! the same socket toward the candidates the server offered, as the
//! round's dialer, and the candidate a punch of the server's came back
//! from is one a direct connection reaches. The app opens that connection
//! at once, while both NATs still hold the hole, and its later sockets
//! share it.
//!
//! A NAT maps IPv4 and IPv6 apart, and the server may reach only one of
//! them. So before it asks, the app gathers: over a connection of its own
//! from the same socket to the relay in the other family the host resolves
//! to, it sends the gather request, `POST <punch path>/gather`, and the
//! server punches toward where the relay saw each request arrive from.
//! The app punches only toward candidates of a family it reached the relay
//! over. Without a relay address in the other family, or a connection
//! there, the round runs over the one family as before.

use std::collections::HashMap;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::net::SocketAddr;
use std::ops::ControlFlow;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_h3::{
    Families, GATHER_WITHIN, Gathered, MAX_PUNCH_GATHER, OpenError, PUNCH_GATHER_HEADER,
    PUNCH_KEY_LEN, PUNCH_WITHIN, PunchKey, PunchRole, Unanswered, gather, punch,
};
use http::{HeaderValue, Method, Request};
use quinn::ConnectionError;
use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{self, Instant};
use url::Url;

use crate::socket::{Failure, add_fields};
use crate::{Dialer, SocketError};

const HTTPS: &str = "https";
const URL_SYNTAX: &str = "syntax";
const URL_SCHEME: &str = "scheme";
const URL_HOST: &str = "host";
/// What the gather request's path adds to the punch request's.
const GATHER_SUFFIX: &str = "/gather";
/// The most bytes of an offer read.
const MAX_OFFER: u64 = 16 * 1024;
/// The most candidates of an offer punched toward.
const MAX_CANDIDATES: usize = 16;
const SESSION_FAILED: &str = "the session to the server failed";

/// Why a punch round did not run.
#[derive(Debug, Error)]
pub enum PunchError {
    #[error(transparent)]
    Request(#[from] SocketError),
    #[error("no session to the server: {0}")]
    Unreached(String),
    #[error("the punch request was not answered in time")]
    TimedOut,
    #[error("the server answered the punch request with status {0}")]
    Refused(u16),
    #[error("the server's punch offer cannot be read: {0}")]
    Offer(String),
    #[error("a punch round of that number already runs")]
    RoundTaken,
    #[error(
        "the session to the server runs past the relay, and only one through it is offered a punch round"
    )]
    PastTheRelay,
    #[error("a punch got through to {0}, yet no connection opened through the hole")]
    Unopened(SocketAddr),
}

impl From<Failure> for PunchError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Unanswered { reason, .. } => Self::Unreached(reason),
            Failure::Answered => Self::Unreached(SESSION_FAILED.to_owned()),
        }
    }
}

impl From<OpenError> for PunchError {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::Refused { status, .. } => Self::Refused(status),
            error => Self::Unreached(error.to_string()),
        }
    }
}

#[derive(Deserialize)]
struct OfferedCandidate {
    address: SocketAddr,
}

/// The server's offer, as it tells it. A server from before gathering
/// tells no targets.
#[derive(Deserialize)]
struct Offered {
    round: String,
    key: String,
    candidates: Vec<OfferedCandidate>,
    #[serde(default)]
    targets: Vec<SocketAddr>,
    in_ms: String,
}

/// A punch round the server offered: its number and key, where to punch
/// toward, where the server punches toward, and how long after the offer
/// the server starts punching.
#[derive(Debug)]
pub(crate) struct Offer {
    round: u64,
    key: [u8; PUNCH_KEY_LEN],
    candidates: Vec<SocketAddr>,
    targets: Vec<SocketAddr>,
    starts_in: Duration,
}

impl Offer {
    pub(crate) fn parse(body: &[u8]) -> Result<Self, PunchError> {
        let unreadable = |error: &dyn ToString| PunchError::Offer(error.to_string());
        let offered: Offered = serde_json::from_slice(body).map_err(|error| unreadable(&error))?;
        let key = URL_SAFE_NO_PAD
            .decode(offered.key)
            .map_err(|error| unreadable(&error))?
            .try_into()
            .map_err(|_| PunchError::Offer(format!("the key is not {PUNCH_KEY_LEN} bytes")))?;
        Ok(Self {
            round: offered.round.parse().map_err(|error| unreadable(&error))?,
            key,
            candidates: offered
                .candidates
                .into_iter()
                .map(|candidate| candidate.address)
                .take(MAX_CANDIDATES)
                .collect(),
            targets: offered.targets.into_iter().take(MAX_CANDIDATES).collect(),
            starts_in: Duration::from_millis(
                offered.in_ms.parse().map_err(|error| unreadable(&error))?,
            ),
        })
    }
}

/// An address family, as a gather's outcome names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    V4,
    V6,
}

impl Family {
    fn of(address: SocketAddr) -> Self {
        if address.ip().to_canonical().is_ipv6() {
            Self::V6
        } else {
            Self::V4
        }
    }

    fn other(self) -> Self {
        match self {
            Self::V4 => Self::V6,
            Self::V6 => Self::V4,
        }
    }
}

impl Display for Family {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::V4 => "v4",
            Self::V6 => "v6",
        })
    }
}

/// Roughly why a gather's connection or request failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failed {
    TimedOut,
    /// The relay or the server closed the connection.
    Refused,
    /// No dial could start, such as toward a family the socket cannot send to.
    Unstarted,
    /// The request went out and no answer came.
    Lost,
    Other,
}

impl Failed {
    fn of(error: &Unanswered) -> Self {
        match error {
            Unanswered::TimedOut | Unanswered::Connection(ConnectionError::TimedOut) => {
                Self::TimedOut
            }
            Unanswered::Connection(
                ConnectionError::ConnectionClosed(_)
                | ConnectionError::ApplicationClosed(_)
                | ConnectionError::Reset
                | ConnectionError::VersionMismatch,
            ) => Self::Refused,
            Unanswered::Connect(_) | Unanswered::Endpoint(_) => Self::Unstarted,
            _ => Self::Other,
        }
    }
}

impl Display for Failed {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TimedOut => "timeout",
            Self::Refused => "refused",
            Self::Unstarted => "unstarted",
            Self::Lost => "lost",
            Self::Other => "other",
        })
    }
}

/// How the gather before a punch round went, which the punch request tells
/// the server in [`PUNCH_GATHER_HEADER`] for its log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gathering {
    /// The relay's host resolved to these addresses of each family, none
    /// of the family the shared session does not use.
    OneFamily { ipv4: usize, ipv6: usize },
    /// The relay's host did not resolve.
    Unresolved,
    /// No connection reached the relay in `family`.
    Unreached { family: Family, failed: Failed },
    /// The server answered the gather in `family` with `status`.
    Refused { family: Family, status: u16 },
    /// The gather in `family` reached the relay and got no answer.
    Unanswered { family: Family, failed: Failed },
    /// The server kept the address the gather in `family` arrived from.
    Gathered { family: Family },
}

impl Gathering {
    /// What the server's log shows: short ASCII, at most
    /// [`MAX_PUNCH_GATHER`] bytes.
    fn token(self) -> String {
        let mut token = self.to_string();
        token.truncate(MAX_PUNCH_GATHER);
        token
    }
}

impl Display for Gathering {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::OneFamily { ipv4, ipv6 } => write!(formatter, "one-family v6={ipv6} v4={ipv4}"),
            Self::Unresolved => formatter.write_str("unresolved"),
            Self::Unreached { family, failed } => write!(formatter, "unreached {family} {failed}"),
            Self::Refused { family, status } => write!(formatter, "refused {family} {status}"),
            Self::Unanswered { family, failed } => {
                write!(formatter, "unanswered {family} {failed}")
            }
            Self::Gathered { family } => write!(formatter, "gathered {family}"),
        }
    }
}

/// A `POST` to `target` with `headers`.
fn post(target: &Url, headers: &HashMap<String, String>) -> Result<Request<()>, SocketError> {
    let invalid = || SocketError::Url {
        part: URL_SYNTAX.to_owned(),
    };
    let mut request = Request::builder().method(Method::POST).uri(target.as_str());
    let fields = request.headers_mut().ok_or_else(invalid)?;
    add_fields(fields, target, headers)?;
    request.body(()).map_err(|_| invalid())
}

/// The candidates of `offered` in `families`, those the device's socket
/// reached the relay over: a punch toward another family leaves by no
/// route, or toward no mapping the server learned.
fn punchable(offered: &[SocketAddr], families: Families) -> Vec<SocketAddr> {
    offered
        .iter()
        .copied()
        .filter(|candidate| families.holds(*candidate))
        .collect()
}

impl Dialer {
    /// Asks the server at `url`, an `https:` URL, for a punch round over
    /// the session the sockets to its host share, with `headers`, then
    /// punches toward the candidates it offers as the round's dialer, from
    /// the endpoint's socket. First it gathers, so the server punches
    /// toward the mapping the device's NAT gives each family it has. Once a
    /// punch of the server's came, it opens a connection through the hole
    /// at once, which later sockets take, as [`Self::open_through`] does.
    /// The candidate that punch came from, `None` once the round ended
    /// without one, or [`PunchError::Unopened`] when no connection opened
    /// there. While the host's sockets go past the relay, it asks nothing,
    /// as the server offers rounds only through it.
    pub async fn punch(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
    ) -> Result<Option<SocketAddr>, PunchError> {
        let invalid = |part: &str| SocketError::Url {
            part: part.to_owned(),
        };
        let target = Url::parse(url).map_err(|_| invalid(URL_SYNTAX))?;
        if target.scheme() != HTTPS {
            return Err(invalid(URL_SCHEME).into());
        }
        let host = target.host_str().ok_or_else(|| invalid(URL_HOST))?;
        let port = target
            .port_or_known_default()
            .ok_or_else(|| invalid(URL_HOST))?;
        let mut request = post(&target, headers)?;
        let mut gathering = target.clone();
        gathering.set_path(&format!("{}{GATHER_SUFFIX}", target.path()));
        let gathering = post(&gathering, headers)?;
        if self.goes_past_the_relay(host, port) {
            return Err(PunchError::PastTheRelay);
        }
        let moves = self.moves();
        let timing = self.timing();
        let lease = time::timeout(timing.open_within, self.lease(host, port))
            .await
            .map_err(|_| PunchError::TimedOut)??;
        if lease.direct() {
            return Err(PunchError::PastTheRelay);
        }
        let relayed = lease.session().connection().remote_address();
        let (families, gathering) = self.gather(host, port, gathering, relayed).await;
        if let Ok(told) = HeaderValue::from_str(&gathering.token()) {
            request.headers_mut().insert(PUNCH_GATHER_HEADER, told);
        }
        let deadline = Instant::now() + timing.open_within;
        let body = time::timeout(timing.answer_within, async {
            let mut answer = lease
                .session()
                .send(request, deadline)
                .await?
                .answer()
                .await?;
            let unread = |error: io::Error| PunchError::Offer(error.to_string());
            answer.socket.shutdown().await.map_err(unread)?;
            let mut body = Vec::new();
            (&mut answer.socket)
                .take(MAX_OFFER)
                .read_to_end(&mut body)
                .await
                .map_err(unread)?;
            Ok::<_, PunchError>(body)
        })
        .await
        .map_err(|_| PunchError::TimedOut)??;
        drop(lease);
        let offer = Offer::parse(&body)?;
        let candidates = punchable(&offer.candidates, families);
        tracing::info!(
            %host,
            ?relayed,
            ?families,
            %gathering,
            server_targets = ?offer.targets,
            ?candidates,
            "punching toward a server"
        );
        let Some(through) = self.punch_offered(&offer, &candidates).await? else {
            tracing::info!(%host, ?candidates, "no punch from the server got through");
            return Ok(None);
        };
        tracing::info!(%host, %through, "a punch from the server got through");
        if !self.open_through(host, port, through, moves).await {
            tracing::info!(%host, %through, "no connection opened through the hole");
            return Err(PunchError::Unopened(through));
        }
        tracing::info!(%host, %through, "a connection opened through the hole");
        Ok(Some(through))
    }

    /// Sends `request`, a gather request to the server at `host` and
    /// `port`, from the endpoint's socket, over a connection of its own to
    /// the relay in the family `host` resolves to besides that of
    /// `relayed`, where the session the sockets share reached the relay.
    /// The server then keeps the address the relay saw it arrive from for
    /// the next round. The families a connection reached the relay over,
    /// and how the gather went.
    async fn gather(
        &self,
        host: &str,
        port: u16,
        request: Request<()>,
        relayed: SocketAddr,
    ) -> (Families, Gathering) {
        let families = Families::of([relayed]);
        let family = Family::of(relayed).other();
        let resolved = match self.resolve(host, port).await {
            Ok(resolved) => resolved,
            Err(error) => {
                tracing::debug!(%host, %error, "no addresses of the relay to gather at");
                return (families, Gathering::Unresolved);
            }
        };
        let others: Vec<SocketAddr> = resolved
            .iter()
            .copied()
            .filter(|address| !families.holds(*address))
            .collect();
        if others.is_empty() {
            let count = |of| {
                resolved
                    .iter()
                    .filter(|address| Family::of(**address) == of)
                    .count()
            };
            let ipv4 = count(Family::V4);
            let ipv6 = count(Family::V6);
            return (families, Gathering::OneFamily { ipv4, ipv6 });
        }
        let (endpoint, client) = self.endpoint();
        let within = GATHER_WITHIN.min(self.timing().open_within);
        match gather(endpoint, client, &others, host, request, within).await {
            Gathered::Unreached(error) => {
                tracing::debug!(%host, ?others, %error, "no connection to the relay in another family");
                let failed = Failed::of(&error);
                (families, Gathering::Unreached { family, failed })
            }
            Gathered::Reached { at, answer } => {
                let gathering = match &answer {
                    Ok(()) => Gathering::Gathered { family },
                    Err(OpenError::Refused { status, .. }) => Gathering::Refused {
                        family,
                        status: *status,
                    },
                    Err(OpenError::Unanswered(error)) => Gathering::Unanswered {
                        family,
                        failed: Failed::of(error),
                    },
                    Err(OpenError::Lost(_)) => Gathering::Unanswered {
                        family,
                        failed: Failed::Lost,
                    },
                };
                if let Err(error) = answer {
                    tracing::debug!(%host, %at, %error, "the server kept no address gathered");
                }
                (families.with(at), gathering)
            }
        }
    }

    /// Punches toward `candidates` of `offer` as the round's dialer.
    async fn punch_offered(
        &self,
        offer: &Offer,
        candidates: &[SocketAddr],
    ) -> Result<Option<SocketAddr>, PunchError> {
        if candidates.is_empty() {
            return Ok(None);
        }
        let puncher = self.puncher();
        let mut heard = puncher.listen(offer.round).ok_or(PunchError::RoundTaken)?;
        let mut through = None;
        punch(
            &puncher,
            &mut heard,
            &PunchKey::new(&offer.key),
            PunchRole::Dialer,
            candidates,
            PUNCH_WITHIN + offer.starts_in.min(PUNCH_WITHIN),
            |from| {
                through = Some(from);
                ControlFlow::Break(())
            },
        )
        .await;
        Ok(through)
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use caudra_h3::{Families, MAX_PUNCH_GATHER, Unanswered};
    use quinn::{ConnectError, ConnectionError};
    use serde_json::json;
    use test_case::test_case;

    use super::{Failed, Family, Gathering, Offer, PunchError, punchable};

    const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";
    const SHORT_KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";
    const CANDIDATE: &str = "203.0.113.7:51234";
    const CANDIDATE_V6: &str = "[2001:db8::22]:41641";
    const SEEN_V4: &str = "198.51.100.4:51000";
    const SEEN_V6: &str = "[2001:db8:7::9]:51000";

    #[test]
    fn an_offer_reads_as_the_server_tells_it() {
        let body = json!({
            "round": "81985529216486895",
            "key": KEY,
            "seen": "198.51.100.4:51000",
            "candidates": [{"address": CANDIDATE, "via": "public"}, {"address": "[2001:db8::22]:41641", "via": "later"}],
            "in_ms": "50",
        });

        let offer = Offer::parse(body.to_string().as_bytes()).unwrap();

        assert_eq!(offer.round, 81_985_529_216_486_895);
        assert_eq!(offer.key, [7; 32]);
        assert_eq!(
            offer.candidates,
            [
                CANDIDATE.parse().unwrap(),
                "[2001:db8::22]:41641".parse().unwrap()
            ]
        );
        assert_eq!(offer.starts_in.as_millis(), 50);
        assert!(offer.targets.is_empty());
    }

    #[test]
    fn an_offer_reads_where_the_server_punches_toward() {
        let body = json!({
            "round": "1",
            "key": KEY,
            "seen": SEEN_V6,
            "candidates": [{"address": CANDIDATE, "via": "public"}],
            "targets": [SEEN_V4],
            "in_ms": "50",
        });

        let offer = Offer::parse(body.to_string().as_bytes()).unwrap();

        assert_eq!(offer.targets, [SEEN_V4.parse().unwrap()]);
    }

    /// A phone that reached the relay over IPv4 alone never punches toward
    /// the server's IPv6 candidate, which no route of its leads to.
    #[test_case(&[SEEN_V4], &[CANDIDATE] ; "ipv4")]
    #[test_case(&["[::ffff:198.51.100.4]:51000"], &[CANDIDATE] ; "ipv4_mapped")]
    #[test_case(&[SEEN_V6], &[CANDIDATE_V6] ; "ipv6")]
    #[test_case(&[SEEN_V6, SEEN_V4], &[CANDIDATE, CANDIDATE_V6] ; "both")]
    fn a_phone_punches_only_toward_candidates_of_families_it_reached(
        reached: &[&str],
        expected: &[&str],
    ) {
        let address = |text: &&str| -> SocketAddr { text.parse().unwrap() };
        let families = Families::of(reached.iter().map(address));

        let candidates = punchable(&[address(&CANDIDATE), address(&CANDIDATE_V6)], families);

        assert_eq!(candidates, expected.iter().map(address).collect::<Vec<_>>());
    }

    #[test_case(Gathering::OneFamily { ipv4: 0, ipv6: 2 }, "one-family v6=2 v4=0" ; "one_family")]
    #[test_case(Gathering::OneFamily { ipv4: usize::MAX, ipv6: usize::MAX }, "one-family v6=18446744073709551615 v4=18446744073709551615" ; "one_family_resolving_the_most")]
    #[test_case(Gathering::Unresolved, "unresolved" ; "unresolved")]
    #[test_case(Gathering::Unreached { family: Family::V4, failed: Failed::TimedOut }, "unreached v4 timeout" ; "unreached")]
    #[test_case(Gathering::Refused { family: Family::V4, status: 409 }, "refused v4 409" ; "refused")]
    #[test_case(Gathering::Unanswered { family: Family::V6, failed: Failed::Lost }, "unanswered v6 lost" ; "unanswered")]
    #[test_case(Gathering::Gathered { family: Family::V4 }, "gathered v4" ; "gathered")]
    fn a_gather_tells_the_server_how_it_went_in_short_visible_ascii(
        gathering: Gathering,
        expected: &str,
    ) {
        let token = gathering.token();

        assert_eq!(token, expected);
        assert!(token.len() <= MAX_PUNCH_GATHER, "{token}");
        assert!(
            token
                .bytes()
                .all(|byte| byte == b' ' || byte.is_ascii_graphic()),
            "{token}"
        );
    }

    #[test_case(Unanswered::TimedOut, Failed::TimedOut ; "timed_out")]
    #[test_case(Unanswered::Connection(ConnectionError::TimedOut), Failed::TimedOut ; "handshake_timed_out")]
    #[test_case(Unanswered::Connection(ConnectionError::Reset), Failed::Refused ; "reset")]
    #[test_case(Unanswered::Connect(ConnectError::InvalidRemoteAddress(CANDIDATE.parse().unwrap())), Failed::Unstarted ; "unaddressable")]
    #[test_case(Unanswered::NoExtendedConnect, Failed::Other ; "other")]
    fn a_failed_gather_names_roughly_why(error: Unanswered, expected: Failed) {
        assert_eq!(Failed::of(&error), expected);
    }

    #[test_case(json!({"round": "1", "key": SHORT_KEY, "candidates": [], "in_ms": "50"}) ; "a_short_key")]
    #[test_case(json!({"round": "-1", "key": KEY, "candidates": [], "in_ms": "50"}) ; "a_negative_round")]
    #[test_case(json!({"round": "1", "key": KEY, "candidates": [{"address": "nowhere"}], "in_ms": "50"}) ; "a_candidate_that_is_no_address")]
    #[test_case(json!({"round": "1", "key": KEY, "candidates": []}) ; "no_start")]
    fn a_misshapen_offer_is_refused(body: serde_json::Value) {
        let parsed = Offer::parse(body.to_string().as_bytes());

        assert!(matches!(parsed, Err(PunchError::Offer(_))), "{parsed:?}");
    }
}
