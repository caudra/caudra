//! Hole punching toward a connect host past the relay: the app asks the
//! server for a punch round over the QUIC connection its sockets share,
//! which runs through the relay, so the server punches toward the mapping
//! the app's NAT gave that connection's socket. The app then punches from
//! the same socket toward the candidates the server offered, as the
//! round's dialer, and the candidate a punch of the server's came back
//! from is one a direct connection reaches.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::ops::ControlFlow;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_h3::{OpenError, PUNCH_KEY_LEN, PUNCH_WITHIN, PunchKey, PunchRole, punch};
use http::{Method, Request};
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

/// The server's offer, as it tells it.
#[derive(Deserialize)]
struct Offered {
    round: String,
    key: String,
    candidates: Vec<OfferedCandidate>,
    in_ms: String,
}

/// A punch round the server offered: its number and key, where to punch
/// toward, and how long after the offer the server starts punching.
#[derive(Debug)]
pub(crate) struct Offer {
    round: u64,
    key: [u8; PUNCH_KEY_LEN],
    candidates: Vec<SocketAddr>,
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
            starts_in: Duration::from_millis(
                offered.in_ms.parse().map_err(|error| unreadable(&error))?,
            ),
        })
    }
}

impl Dialer {
    /// Asks the server at `url`, an `https:` URL, for a punch round over
    /// the session the sockets to its host share, with `headers`, then
    /// punches toward the candidates it offers as the round's dialer, from
    /// the endpoint's socket. The candidate a punch of the server's came
    /// from, or `None` once the round ended without one.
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
        let mut request = Request::builder().method(Method::POST).uri(target.as_str());
        let fields = request.headers_mut().ok_or_else(|| invalid(URL_SYNTAX))?;
        add_fields(fields, &target, headers)?;
        let request = request.body(()).map_err(|_| invalid(URL_SYNTAX))?;
        let timing = self.timing();
        let lease = time::timeout(timing.open_within, self.lease(host, port))
            .await
            .map_err(|_| PunchError::TimedOut)??;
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
        self.punch_offered(&offer).await
    }

    /// Punches toward the candidates of `offer` as the round's dialer.
    async fn punch_offered(&self, offer: &Offer) -> Result<Option<SocketAddr>, PunchError> {
        let puncher = self.puncher();
        let mut heard = puncher.listen(offer.round).ok_or(PunchError::RoundTaken)?;
        let mut through = None;
        punch(
            &puncher,
            &mut heard,
            &PunchKey::new(&offer.key),
            PunchRole::Dialer,
            &offer.candidates,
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
    use serde_json::json;
    use test_case::test_case;

    use super::{Offer, PunchError};

    const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";
    const SHORT_KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";
    const CANDIDATE: &str = "203.0.113.7:51234";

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
