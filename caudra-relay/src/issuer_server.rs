//! The issuer's listener: mutual TLS that admits only the relays its pins name, in front of the
//! device authority, and tells it the location of the relay each request came through.

use std::{
    collections::HashSet, future::Future, net::SocketAddr, pin::pin, str::FromStr, sync::Arc,
    time::Duration,
};

use axum::{Extension, Router, middleware, routing::get};
use caudra_connect::api::PATH_HEALTH;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use thiserror::Error;
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, info, warn};

use crate::{
    api::log_request,
    authority::{Authority, RelayLocation},
    dns::is_dns_label,
    identity::{CertPin, Identity, IdentityError, PinError},
    registry::RegistryError,
};

const TLS_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
const HEADER_READ_DEADLINE: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
const PATH_METRICS: &str = "/metrics";
const HEALTHY: &str = "ok";
const ENTRY_SEPARATOR: char = ',';
const LOCATION_SEPARATOR: char = '=';

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RelaysError {
    #[error("no relay is named: give <location>=<sha256> entries, or one bare <sha256>")]
    Empty,
    #[error(
        "a bare pin and <location>=<sha256> entries are mixed: label every relay, or give one bare pin"
    )]
    Mixed,
    #[error("location {0:?} is not a lower-case DNS label of letters, digits and hyphens")]
    Location(String),
    #[error("location {0:?} is named twice")]
    DuplicateLocation(String),
    #[error("one certificate is pinned for two locations")]
    DuplicatePin,
    #[error(transparent)]
    Pin(#[from] PinError),
}

/// The relays an issuer admits, each by the pin of its certificate, and the location each
/// serves. One unlabeled relay serves the empty location, as a deployment without locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayPins(Vec<(String, CertPin)>);

impl RelayPins {
    /// One relay serving the empty location.
    pub fn single(pin: CertPin) -> Self {
        Self(vec![(String::new(), pin)])
    }

    /// Refuses locations that are not DNS labels, a location or a pin named twice, and no
    /// relay. All-zero pins match nothing, so several may stand for relays not set up yet.
    pub fn new(relays: Vec<(String, CertPin)>) -> Result<Self, RelaysError> {
        if relays.is_empty() {
            return Err(RelaysError::Empty);
        }
        let unlabeled = matches!(relays.as_slice(), [(location, _)] if location.is_empty());
        let mut locations = HashSet::new();
        let mut pins = HashSet::new();
        for (location, pin) in &relays {
            if !unlabeled && !is_dns_label(location) {
                return Err(RelaysError::Location(location.clone()));
            }
            if !locations.insert(location.as_str()) {
                return Err(RelaysError::DuplicateLocation(location.clone()));
            }
            if !pin.is_unset() && !pins.insert(*pin) {
                return Err(RelaysError::DuplicatePin);
            }
        }
        Ok(Self(relays))
    }

    /// Every location a relay serves, the empty one for an unlabeled relay.
    pub fn locations(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|(location, _)| location.clone())
            .collect()
    }

    /// Every location whose relay's pin is set, which only those relays serve.
    fn pinned_locations(&self) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, pin)| !pin.is_unset())
            .map(|(location, _)| location.clone())
            .collect()
    }

    fn pins(&self) -> Vec<CertPin> {
        self.0.iter().map(|&(_, pin)| pin).collect()
    }

    /// The location of the relay whose certificate `pin` names.
    fn location(&self, pin: CertPin) -> Option<&str> {
        self.0
            .iter()
            .find(|&&(_, pinned)| !pinned.is_unset() && pinned == pin)
            .map(|(location, _)| location.as_str())
    }
}

/// `<location>=<sha256>` entries separated by commas, or one bare `<sha256>` for a relay
/// without a location.
impl FromStr for RelayPins {
    type Err = RelaysError;

    fn from_str(text: &str) -> Result<Self, RelaysError> {
        let entries: Vec<&str> = text
            .split(ENTRY_SEPARATOR)
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .collect();
        let bare = entries
            .iter()
            .filter(|entry| !entry.contains(LOCATION_SEPARATOR))
            .count();
        if bare > 0 && entries.len() > 1 {
            return Err(RelaysError::Mixed);
        }
        let relays = entries
            .into_iter()
            .map(|entry| match entry.split_once(LOCATION_SEPARATOR) {
                Some((location, _)) if !is_dns_label(location.trim()) => {
                    Err(RelaysError::Location(location.trim().to_owned()))
                }
                Some((location, pin)) => Ok((location.trim().to_owned(), pin.trim().parse()?)),
                None => Ok((String::new(), entry.parse()?)),
            })
            .collect::<Result<_, RelaysError>>()?;
        Self::new(relays)
    }
}

#[derive(Debug, Error)]
pub enum IssuerStartError {
    #[error(
        "the registry holds devices in locations no relay is pinned for: {}. Set each location's relay pin in --relays, or revoke its devices with `caudra-relay issuer revoke --device <name>`. For devices without a location (\"\"), keep the bare pin until they expire, or revoke them",
        describe_stranded(.0)
    )]
    Stranded(Vec<(String, u64)>),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// `"eu" (2 devices), "" (1 device)`, the empty location being a deployment without locations.
fn describe_stranded(stranded: &[(String, u64)]) -> String {
    stranded
        .iter()
        .map(|(location, count)| match count {
            1 => format!("{location:?} (1 device)"),
            count => format!("{location:?} ({count} devices)"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub struct IssuerServer {
    authority: Arc<Authority>,
    relays: Arc<RelayPins>,
    acceptor: TlsAcceptor,
    router: Router,
    drain: Duration,
}

impl IssuerServer {
    /// Serves `authority` as `identity` to the relays `relays` pins, each for its location. A
    /// shutdown waits up to `drain` for requests and orders in flight. Refuses to serve while
    /// the registry holds devices that are not revoked in a location without a set pin, which
    /// no relay would serve until they expire.
    pub async fn new(
        authority: Arc<Authority>,
        identity: &Identity,
        relays: RelayPins,
        drain: Duration,
    ) -> Result<Self, IssuerStartError> {
        let stranded = authority.stranded(&relays.pinned_locations()).await?;
        if !stranded.is_empty() {
            return Err(IssuerStartError::Stranded(stranded));
        }
        for (location, pin) in &relays.0 {
            if pin.is_unset() {
                warn!(
                    location,
                    "the relay pin is all zeros, so the issuer refuses that relay until it is set"
                );
            }
        }
        let acceptor = TlsAcceptor::from(Arc::new(identity.server_config(&relays.pins())?));
        let router = authority
            .router()
            .route_layer(middleware::from_fn(log_request));
        Ok(Self {
            authority,
            relays: Arc::new(relays),
            acceptor,
            router,
            drain,
        })
    }

    /// The server with `map` applied to the router that answers the relays.
    #[cfg(debug_assertions)]
    pub(crate) fn map_router(mut self, map: impl FnOnce(Router) -> Router) -> Self {
        self.router = map(self.router);
        self
    }

    /// `/metrics`, and `/healthz`, which answer as soon as they listen.
    pub fn metrics_router(&self) -> Router {
        let authority = Arc::clone(&self.authority);
        Router::new()
            .route(
                PATH_METRICS,
                get(move || async move { authority.render_metrics() }),
            )
            .route(PATH_HEALTH, get(|| async { HEALTHY }))
    }

    /// Serves until `shutdown` resolves, then stops accepting and waits for open requests and
    /// orders in flight, up to the drain.
    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()>) {
        let mut shutdown = pin!(shutdown);
        let draining = CancellationToken::new();
        let connections = TaskTracker::new();
        loop {
            let accepted = tokio::select! {
                () = shutdown.as_mut() => break,
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, peer)) => {
                    connections.spawn(connection(
                        self.acceptor.clone(),
                        Arc::clone(&self.relays),
                        self.router.clone(),
                        stream,
                        peer,
                        draining.clone(),
                    ));
                }
                Err(error) => {
                    warn!(%error, "accepting a connection failed");
                    sleep(ACCEPT_BACKOFF).await;
                }
            }
        }
        drop(listener);
        info!(drain_secs = self.drain.as_secs(), "draining");
        draining.cancel();
        connections.close();
        let drained = async {
            connections.wait().await;
            self.authority.drain().await;
        };
        if timeout(self.drain, drained).await.is_err() {
            warn!("drain deadline passed, stopping with requests still open");
        }
        info!("stopped");
    }
}

/// Serves one relay's connection, each request carrying the location its certificate's pin
/// names.
async fn connection(
    acceptor: TlsAcceptor,
    relays: Arc<RelayPins>,
    router: Router,
    stream: TcpStream,
    peer: SocketAddr,
    draining: CancellationToken,
) {
    let tls = match timeout(TLS_HANDSHAKE_DEADLINE, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(error)) => {
            warn!(peer = %peer.ip(), %error, "refused a connection that did not prove the pinned relay");
            return;
        }
        Err(_) => {
            warn!(peer = %peer.ip(), "a connection did not finish its TLS handshake in time");
            return;
        }
    };
    let location = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .and_then(|certificate| relays.location(CertPin::of(certificate)));
    let Some(location) = location else {
        warn!(peer = %peer.ip(), "refused a connection whose certificate names no relay location");
        return;
    };
    let router = router.layer(Extension(RelayLocation(location.to_owned())));
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_READ_DEADLINE)
            .serve_connection(TokioIo::new(tls), TowerToHyperService::new(router))
    );
    let served = tokio::select! {
        served = connection.as_mut() => served,
        () = draining.cancelled() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = served {
        debug!(peer = %peer.ip(), %error, "relay connection ended");
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{RelayPins, RelaysError};
    use crate::identity::{CertPin, Identity, PinError};

    const EU: &str = "eu";
    const US: &str = "us";
    const PIN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const OTHER_PIN: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const ZERO_PIN: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const NAME: &str = "caudra-relay";

    fn pin(text: &str) -> CertPin {
        text.parse().unwrap()
    }

    #[test_case(&format!("eu={PIN},us={OTHER_PIN}"), &[(EU, PIN), (US, OTHER_PIN)] ; "labeled")]
    #[test_case(&format!(" eu = {PIN} , us={OTHER_PIN}, "), &[(EU, PIN), (US, OTHER_PIN)] ; "spaces_and_trailing_comma")]
    #[test_case(PIN, &[("", PIN)] ; "bare")]
    #[test_case(&format!("eu={PIN}"), &[(EU, PIN)] ; "one_labeled")]
    #[test_case(&format!("eu={ZERO_PIN},us={ZERO_PIN}"), &[(EU, ZERO_PIN), (US, ZERO_PIN)] ; "unset_pins_repeat")]
    fn relays_parse(text: &str, relays: &[(&str, &str)]) {
        let expected = RelayPins(
            relays
                .iter()
                .map(|&(location, text)| (location.to_owned(), pin(text)))
                .collect(),
        );
        assert_eq!(text.parse(), Ok(expected));
    }

    #[test_case("", RelaysError::Empty ; "empty")]
    #[test_case(&format!("{PIN},us={OTHER_PIN}"), RelaysError::Mixed ; "mixed")]
    #[test_case(&format!("{PIN},{OTHER_PIN}"), RelaysError::Mixed ; "two_bare")]
    #[test_case(&format!("eu={PIN},eu={OTHER_PIN}"), RelaysError::DuplicateLocation(EU.into()) ; "duplicate_location")]
    #[test_case(&format!("eu={PIN},us={PIN}"), RelaysError::DuplicatePin ; "duplicate_pin")]
    #[test_case(&format!("EU={PIN}"), RelaysError::Location("EU".into()) ; "upper_case_location")]
    #[test_case(&format!("e.u={PIN}"), RelaysError::Location("e.u".into()) ; "dotted_location")]
    #[test_case(&format!("-eu={PIN}"), RelaysError::Location("-eu".into()) ; "leading_hyphen")]
    #[test_case(&format!("={PIN}"), RelaysError::Location(String::new()) ; "empty_label")]
    #[test_case("eu=REPLACE_WITH_RELAY_CERT_SHA256", RelaysError::Pin(PinError) ; "placeholder_pin")]
    fn bad_relays_are_refused(text: &str, error: RelaysError) {
        assert_eq!(text.parse::<RelayPins>(), Err(error));
    }

    #[test]
    fn a_pin_maps_to_its_location_and_an_unknown_or_unset_pin_to_none() {
        let (european, _) = Identity::generate(NAME).unwrap();
        let (american, _) = Identity::generate(NAME).unwrap();
        let (stranger, _) = Identity::generate(NAME).unwrap();
        let relays = RelayPins::new(vec![
            (EU.into(), european.pin()),
            (US.into(), american.pin()),
            ("pending".into(), pin(ZERO_PIN)),
        ])
        .unwrap();
        assert_eq!(relays.location(european.pin()), Some(EU));
        assert_eq!(relays.location(american.pin()), Some(US));
        assert_eq!(relays.location(stranger.pin()), None);
        assert_eq!(relays.location(pin(ZERO_PIN)), None);
    }
}
