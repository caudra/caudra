//! While a node links to a hub through its connect address, it probes the
//! hub's direct and Tailscale addresses now and then, then the candidates of
//! the hub's direct endpoint, then, over a link through the relay on QUIC,
//! a punch through both ends' NATs toward those candidates, and moves the
//! link to the first that takes a handshake, so a laptop back on the hub's
//! network leaves the relay without waiting for its link to fail.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_link::control::{Counter, DirectCandidate, DirectVia, MAX_DIRECT_CANDIDATES, PunchKey};
use caudra_link::{AddressKind, CloseCode, HubAddress, HubPin, HubPins, LinkError};
use caudra_proxy::ProxyRoute;
use tokio::sync::{oneshot, watch};
use tokio::time;
use url::Url;

use super::dial::LinkStore;
use super::quic;

/// How long after a link through a connect address its first probe runs.
pub(super) const FIRST_PROBE: Duration = Duration::from_secs(5);
/// The wait after the first failed probe, which doubles after each failure.
const PROBE_AFTER_FAILURE: Duration = Duration::from_secs(30);
const LAST_PROBE: Duration = Duration::from_secs(10 * 60);

/// Where a hub's direct endpoint takes connections, as its link told, and
/// the TLS name a dial there names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirectOffer {
    pub(super) server_name: String,
    pub(super) candidates: Vec<DirectCandidate>,
}

/// A hub's answer to a punch request: the round's key, the candidates to
/// punch toward, and how long after it the hub starts punching.
#[derive(Debug)]
pub(super) struct PunchOffer {
    pub(super) key: PunchKey,
    pub(super) candidates: Vec<DirectCandidate>,
    pub(super) in_ms: Counter,
}

type AwaitedPunches = Arc<Mutex<HashMap<u64, oneshot::Sender<PunchOffer>>>>;

/// The [`DirectOffer`] of each hub that made one, in memory only: a hub
/// tells it again over each link. And the punch rounds the node asked its
/// hubs for and awaits the offer of.
pub(super) struct DirectOffers {
    offers: watch::Sender<HashMap<String, DirectOffer>>,
    punches: AwaitedPunches,
}

/// The offer of one punch round, once the hub makes it. Stops awaiting it
/// once dropped.
pub(super) struct AwaitedPunch {
    round: u64,
    offer: oneshot::Receiver<PunchOffer>,
    punches: AwaitedPunches,
}

impl AwaitedPunch {
    pub(super) async fn offer(&mut self) -> Result<PunchOffer, LinkError> {
        (&mut self.offer)
            .await
            .map_err(|_| LinkError::Closed(CloseCode::LinkLost))
    }
}

impl Drop for AwaitedPunch {
    fn drop(&mut self) {
        self.punches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.round);
    }
}

impl DirectOffers {
    pub(super) fn new() -> Self {
        Self {
            offers: watch::Sender::new(HashMap::new()),
            punches: AwaitedPunches::default(),
        }
    }

    /// Awaits the offer of punch round `round`. `None` while the round is
    /// awaited already.
    pub(super) fn await_punch(&self, round: u64) -> Option<AwaitedPunch> {
        let (answer, offer) = oneshot::channel();
        let mut punches = self.punches.lock().unwrap_or_else(PoisonError::into_inner);
        if punches.contains_key(&round) {
            return None;
        }
        punches.insert(round, answer);
        Some(AwaitedPunch {
            round,
            offer,
            punches: Arc::clone(&self.punches),
        })
    }

    /// Hands `offer` to whoever awaits punch round `round`, if anyone does.
    pub(super) fn offered_punch(&self, round: u64, offer: PunchOffer) {
        let awaiting = self
            .punches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&round);
        if let Some(awaiting) = awaiting {
            let _ = awaiting.send(offer);
        }
    }

    /// Keeps what hub `id` offered, forgetting its offer once it names no
    /// candidate.
    pub(super) fn keep(&self, id: &str, offer: DirectOffer) {
        self.offers.send_if_modified(|offers| {
            if offer.candidates.is_empty() {
                return offers.remove(id).is_some();
            }
            if offers.get(id) == Some(&offer) {
                return false;
            }
            offers.insert(id.to_owned(), offer);
            true
        });
    }

    fn subscribe(&self) -> watch::Receiver<HashMap<String, DirectOffer>> {
        self.offers.subscribe()
    }
}

/// What a probe dials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// An address the hub listed.
    Listed(HubAddress),
    /// A candidate of the hub's direct endpoint, over QUIC to `address`
    /// with `url` naming the hub.
    Direct { url: Url, address: SocketAddr },
    /// The candidates of the hub's direct endpoint that a punch from the
    /// link's own socket gets through to, over QUIC with `url` naming the
    /// hub.
    Punch { url: Url },
}

/// How long until the next probe: `first` at the start and after the hub's
/// addresses change, then [`PROBE_AFTER_FAILURE`], twice as long after each
/// further failure, at most [`LAST_PROBE`].
pub(super) struct ProbeSchedule {
    first: Duration,
    wait: Duration,
}

impl ProbeSchedule {
    pub(super) fn new(first: Duration) -> Self {
        Self { first, wait: first }
    }

    pub(super) fn wait(&self) -> Duration {
        self.wait
    }

    pub(super) fn failed(&mut self) {
        self.wait = self
            .wait
            .saturating_mul(2)
            .clamp(PROBE_AFTER_FAILURE, LAST_PROBE);
    }

    fn reset(&mut self) {
        self.wait = self.first;
    }
}

/// What a probe of hub `pin` tries, in turn: the hub's direct and Tailscale
/// addresses in the order it listed them, then the IPv6 and then the public
/// candidates of what it `offered`, then, if the link can `punch`, a punch
/// toward those candidates, less any an HTTP proxy that `route` picks would
/// carry, since a probe would bypass it.
pub(super) fn candidates(
    pin: &HubPin,
    offered: Option<&DirectOffer>,
    punch: bool,
    route: impl Fn(&Url) -> ProxyRoute,
) -> Vec<Target> {
    let listed = pin
        .addresses
        .iter()
        .filter(|address| {
            address.kind != AddressKind::Connect
                && Url::parse(&address.url).is_ok_and(|url| !quic::proxied_by(&url, &route))
        })
        .cloned()
        .map(Target::Listed);
    let reached =
        offered.and_then(|offer| Some((direct_url(pin, &offer.server_name, &route)?, offer)));
    let punched = reached
        .as_ref()
        .filter(|_| punch)
        .map(|(url, _)| Target::Punch { url: url.clone() });
    let mut direct: Vec<_> = reached
        .into_iter()
        .flat_map(|(url, offer)| {
            offer
                .candidates
                .iter()
                .filter(|candidate| candidate.via != DirectVia::Unknown)
                .take(MAX_DIRECT_CANDIDATES)
                .map(move |candidate| (candidate.via, url.clone(), candidate.address))
        })
        .collect();
    direct.sort_by_key(|(via, ..)| *via);
    listed
        .chain(
            direct
                .into_iter()
                .map(|(_, url, address)| Target::Direct { url, address }),
        )
        .chain(punched)
        .collect()
}

/// The URL a dial to the direct endpoint of hub `pin` opens: its connect
/// address at `server_name`, unless an HTTP proxy that `route` picks
/// carries what goes there.
fn direct_url(pin: &HubPin, server_name: &str, route: impl Fn(&Url) -> ProxyRoute) -> Option<Url> {
    let connect = pin
        .addresses
        .iter()
        .find(|address| address.kind == AddressKind::Connect)?;
    let mut url = Url::parse(&connect.url).ok()?;
    url.set_host(Some(server_name)).ok()?;
    (!quic::proxied_by(&url, route)).then_some(url)
}

/// Probes the [`candidates`] of hub `id`'s pin and offer in `store`, with
/// `route` picking proxies, as `schedule` says, until `attempt` proves a
/// link at one: that link and the target. A hub that lists none is probed
/// once it lists or offers some, and a change to what it lists or offers
/// starts the schedule again. Each probe punches too while `punches` has
/// rounds left, each taking one.
pub(super) async fn probe<T, F>(
    store: &LinkStore,
    id: &str,
    schedule: &mut ProbeSchedule,
    punches: &mut u32,
    route: impl Fn(&Url) -> ProxyRoute,
    mut attempt: impl FnMut(Target) -> F,
) -> (T, Target)
where
    F: Future<Output = Result<T, LinkError>>,
{
    let mut saved = store.pins_saved();
    let mut offered = store.direct_offers().subscribe();
    let mut known = Vec::new();
    let punch = *punches > 0;
    loop {
        saved.borrow_and_update();
        let offer = offered.borrow_and_update().get(id).cloned();
        let listed = match store.load_pin(id).await {
            Ok(pin) => pin
                .map(|pin| candidates(&pin, offer.as_ref(), punch, &route))
                .unwrap_or_default(),
            Err(error) => {
                tracing::debug!(hub = id, %error, "could not read the addresses of a hub to probe");
                Vec::new()
            }
        };
        if listed != known {
            schedule.reset();
            known = listed;
        }
        tokio::select! {
            () = time::sleep(schedule.wait()), if !known.is_empty() => {}
            _ = saved.changed() => continue,
            _ = offered.changed() => continue,
        }
        tracing::debug!(
            hub = id,
            addresses = known.len(),
            "probing the direct addresses of a hub"
        );
        for target in &known {
            if let Target::Punch { .. } = target {
                if *punches == 0 {
                    continue;
                }
                *punches -= 1;
            }
            match attempt(target.clone()).await {
                Ok(proved) => return (proved, target.clone()),
                Err(error) => tracing::debug!(
                    hub = id,
                    ?target,
                    %error,
                    "a probe did not link to a hub"
                ),
            }
        }
        schedule.failed();
        #[cfg(test)]
        store.failed_probes().send_modify(|failed| *failed += 1);
        tracing::debug!(hub = id, next = ?schedule.wait(), "no direct address of a hub took a link");
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use caudra_link::control::{DirectCandidate, DirectVia};
    use caudra_link::{
        AddressKind, CloseCode, HubAddress, HubPin, HubPins, LinkError, NodeIdentity, TrustState,
    };
    use caudra_proxy::{ProxyEnv, ProxyRoute};
    use test_case::test_case;
    use tokio::time::{self, Instant};

    use super::{
        DirectOffer, DirectOffers, FIRST_PROBE, LAST_PROBE, PROBE_AFTER_FAILURE, ProbeSchedule,
        Target, candidates, probe,
    };
    use crate::link::dial::LinkStore;
    use crate::test_server::private_dir;

    const HUB: &str = "hub";
    const CONNECT: &str = "wss://quiet-otter.eu.d.caudra.net/api/link";
    const DIRECT: &str = "ws://192.168.1.2:4096/api/link";
    const OTHER_DIRECT: &str = "ws://192.168.1.3:4096/api/link";
    const TAILNET: &str = "ws://100.64.0.1:4096/api/link";
    const PROXY: &str = "http://127.0.0.1:3128";
    const HTTPS_PROXY: &str = "HTTPS_PROXY";
    const NO_PROXY: &str = "NO_PROXY";
    const DIRECT_HOST: &str = "192.168.1.2";
    const PROVED: &str = "proved";
    /// The connect host the hub names its direct endpoint by, with its label.
    const SERVER_NAME: &str = "studio.quiet-otter.eu.d.caudra.net";
    const DIRECT_URL: &str = "wss://studio.quiet-otter.eu.d.caudra.net/api/link";
    const IPV6_CANDIDATE: &str = "[2001:db8:1::22]:41641";
    const PUBLIC_CANDIDATE: &str = "203.0.113.7:51234";
    const LATER_CANDIDATE: &str = "198.51.100.4:41641";
    const FAILED_PROBES: usize = 3;

    fn address(url: &str, kind: AddressKind) -> HubAddress {
        HubAddress {
            url: url.to_owned(),
            kind,
        }
    }

    fn connect() -> HubAddress {
        address(CONNECT, AddressKind::Connect)
    }

    fn direct() -> HubAddress {
        address(DIRECT, AddressKind::Direct)
    }

    fn tailnet() -> HubAddress {
        address(TAILNET, AddressKind::Tailnet)
    }

    fn pin(addresses: Vec<HubAddress>) -> HubPin {
        HubPin {
            id: HUB.to_owned(),
            url: CONNECT.to_owned(),
            url_kind: AddressKind::Connect,
            addresses,
            label: HUB.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
        }
    }

    #[test_case(0, FIRST_PROBE ; "first")]
    #[test_case(1, PROBE_AFTER_FAILURE ; "after_one_failure")]
    #[test_case(2, PROBE_AFTER_FAILURE * 2 ; "after_two_failures")]
    #[test_case(5, PROBE_AFTER_FAILURE * 16 ; "after_five_failures")]
    #[test_case(6, LAST_PROBE ; "capped")]
    #[test_case(40, LAST_PROBE ; "stays_capped")]
    fn probes_back_off_after_each_failure(failures: usize, expected: Duration) {
        let mut schedule = ProbeSchedule::new(FIRST_PROBE);

        for _ in 0..failures {
            schedule.failed();
        }

        assert_eq!(schedule.wait(), expected);
    }

    #[test]
    fn a_reset_probes_soon_again() {
        let mut schedule = ProbeSchedule::new(FIRST_PROBE);
        schedule.failed();
        schedule.failed();

        schedule.reset();

        assert_eq!(schedule.wait(), FIRST_PROBE);
    }

    #[test_case(vec![connect(), direct(), tailnet()], None, None, vec![direct(), tailnet()] ; "direct_and_tailnet_in_order")]
    #[test_case(vec![tailnet(), connect(), direct()], None, None, vec![tailnet(), direct()] ; "the_hubs_order")]
    #[test_case(vec![connect()], None, None, vec![] ; "connect_alone")]
    #[test_case(vec![], None, None, vec![] ; "an_old_pin")]
    #[test_case(vec![connect(), direct(), tailnet()], Some(PROXY), None, vec![] ; "all_through_a_proxy")]
    #[test_case(vec![connect(), direct(), tailnet()], Some(PROXY), Some(DIRECT_HOST), vec![direct()] ; "bypassing_the_proxy")]
    fn probes_try_the_addresses_off_the_relay_that_no_proxy_carries(
        addresses: Vec<HubAddress>,
        proxy: Option<&str>,
        bypass: Option<&str>,
        expected: Vec<HubAddress>,
    ) {
        let env = ProxyEnv::from_lookup(|key| match key {
            HTTPS_PROXY => proxy.map(str::to_owned),
            NO_PROXY => bypass.map(str::to_owned),
            _ => None,
        });

        let tried = candidates(&pin(addresses), None, false, |url| env.route(url));

        assert_eq!(
            tried,
            expected.into_iter().map(Target::Listed).collect::<Vec<_>>()
        );
    }

    fn candidate(address: &str, via: DirectVia) -> DirectCandidate {
        DirectCandidate {
            address: address.parse().unwrap(),
            via,
        }
    }

    fn offer(candidates: Vec<DirectCandidate>) -> DirectOffer {
        DirectOffer {
            server_name: SERVER_NAME.to_owned(),
            candidates,
        }
    }

    fn direct_target(address: &str) -> Target {
        Target::Direct {
            url: DIRECT_URL.parse().unwrap(),
            address: address.parse::<SocketAddr>().unwrap(),
        }
    }

    #[test_case(None, None, vec![Target::Listed(direct()), direct_target(IPV6_CANDIDATE), direct_target(PUBLIC_CANDIDATE)] ; "listed_then_ipv6_then_public")]
    #[test_case(Some(PROXY), None, vec![] ; "all_through_a_proxy")]
    #[test_case(Some(PROXY), Some(SERVER_NAME), vec![direct_target(IPV6_CANDIDATE), direct_target(PUBLIC_CANDIDATE)] ; "bypassing_the_proxy_for_the_hubs_name")]
    fn probes_try_the_direct_endpoint_after_the_listed_addresses(
        proxy: Option<&str>,
        bypass: Option<&str>,
        expected: Vec<Target>,
    ) {
        let env = ProxyEnv::from_lookup(|key| match key {
            HTTPS_PROXY => proxy.map(str::to_owned),
            NO_PROXY => bypass.map(str::to_owned),
            _ => None,
        });
        let offered = offer(vec![
            candidate(PUBLIC_CANDIDATE, DirectVia::Public),
            candidate(LATER_CANDIDATE, DirectVia::Unknown),
            candidate(IPV6_CANDIDATE, DirectVia::Ipv6),
        ]);

        let tried = candidates(
            &pin(vec![connect(), direct()]),
            Some(&offered),
            false,
            |url| env.route(url),
        );

        assert_eq!(tried, expected);
    }

    fn punch_target() -> Target {
        Target::Punch {
            url: DIRECT_URL.parse().unwrap(),
        }
    }

    #[test_case(true, vec![direct_target(PUBLIC_CANDIDATE), punch_target()] ; "punches_last")]
    #[test_case(false, vec![direct_target(PUBLIC_CANDIDATE)] ; "never_punches_unless_it_may")]
    fn probes_punch_after_dialing_each_candidate(punch: bool, expected: Vec<Target>) {
        let offered = offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)]);

        let tried = candidates(&pin(vec![connect()]), Some(&offered), punch, |_| {
            ProxyRoute::direct()
        });

        assert_eq!(tried, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_probe_punches_only_while_rounds_are_left() {
        let (store, _state) = store_listing(vec![connect()]).await;
        store.direct_offers().keep(
            HUB,
            offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)]),
        );
        let tries = Mutex::new(Vec::new());
        let mut punches = 1;

        probe(
            &store,
            HUB,
            &mut ProbeSchedule::new(FIRST_PROBE),
            &mut punches,
            |_| ProxyRoute::direct(),
            |target| {
                let mut tries = tries.lock().unwrap_or_else(PoisonError::into_inner);
                tries.push(target);
                let answer = if tries.len() > FAILED_PROBES {
                    Ok(PROVED)
                } else {
                    unreachable()
                };
                async move { answer }
            },
        )
        .await;

        let direct = direct_target(PUBLIC_CANDIDATE);
        assert_eq!(
            *tries.lock().unwrap(),
            [direct.clone(), punch_target(), direct.clone(), direct]
        );
        assert_eq!(punches, 0);
    }

    #[test]
    fn a_hub_without_a_connect_address_offers_no_direct_target() {
        let offered = offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)]);

        let tried = candidates(&pin(vec![direct()]), Some(&offered), false, |_| {
            ProxyRoute::direct()
        });

        assert_eq!(tried, [Target::Listed(direct())]);
    }

    #[test]
    fn an_offer_of_no_candidates_withdraws_the_last() {
        let offers = DirectOffers::new();
        let told = offers.subscribe();
        offers.keep(
            HUB,
            offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)]),
        );

        offers.keep(HUB, offer(Vec::new()));

        assert!(told.borrow().is_empty());
    }

    /// A store of a node paired with hub [`HUB`], which lists `addresses`.
    async fn store_listing(addresses: Vec<HubAddress>) -> (LinkStore, tempfile::TempDir) {
        let state = private_dir();
        let store = LinkStore::open(state.path()).unwrap();
        store.save_pin(&pin(addresses)).await.unwrap();
        (store, state)
    }

    fn unreachable() -> Result<&'static str, LinkError> {
        Err(LinkError::Closed(CloseCode::LinkLost))
    }

    #[tokio::test(start_paused = true)]
    async fn a_node_probes_again_later_after_each_failure() {
        let (store, _state) = store_listing(vec![connect(), direct()]).await;
        let started = Instant::now();
        let tries = Mutex::new(Vec::new());
        let mut schedule = ProbeSchedule::new(FIRST_PROBE);

        let (proved, at) = probe(
            &store,
            HUB,
            &mut schedule,
            &mut 0,
            |_| ProxyRoute::direct(),
            |_| {
                let mut tries = tries.lock().unwrap_or_else(PoisonError::into_inner);
                tries.push(started.elapsed());
                let answer = if tries.len() > FAILED_PROBES {
                    Ok(PROVED)
                } else {
                    unreachable()
                };
                async move { answer }
            },
        )
        .await;

        assert_eq!((proved, at), (PROVED, Target::Listed(direct())));
        let first = FIRST_PROBE;
        let second = first + PROBE_AFTER_FAILURE;
        let third = second + PROBE_AFTER_FAILURE * 2;
        let fourth = third + PROBE_AFTER_FAILURE * 4;
        assert_eq!(*tries.lock().unwrap(), [first, second, third, fourth]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hub_that_lists_new_addresses_is_probed_soon() {
        let (store, _state) = store_listing(vec![connect()]).await;
        let store = Arc::new(store);
        let started = Instant::now();
        let mut schedule = ProbeSchedule::new(FIRST_PROBE);
        let listing = {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                time::sleep(LAST_PROBE).await;
                let mut relisted = store.load_pin(HUB).await.unwrap().unwrap();
                relisted.addresses = vec![connect(), address(OTHER_DIRECT, AddressKind::Direct)];
                store.save_pin(&relisted).await.unwrap();
            })
        };

        let (proved, at) = probe(
            &store,
            HUB,
            &mut schedule,
            &mut 0,
            |_| ProxyRoute::direct(),
            |_| async { Ok(started.elapsed()) },
        )
        .await;

        listing.await.unwrap();
        assert_eq!(
            at,
            Target::Listed(address(OTHER_DIRECT, AddressKind::Direct))
        );
        assert_eq!(proved, LAST_PROBE + FIRST_PROBE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hub_that_offers_its_direct_endpoint_is_probed_soon() {
        let (store, _state) = store_listing(vec![connect()]).await;
        let store = Arc::new(store);
        let started = Instant::now();
        let mut schedule = ProbeSchedule::new(FIRST_PROBE);
        let offering = {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                time::sleep(LAST_PROBE).await;
                store.direct_offers().keep(
                    HUB,
                    offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)]),
                );
            })
        };

        let (proved, at) = probe(
            &store,
            HUB,
            &mut schedule,
            &mut 0,
            |_| ProxyRoute::direct(),
            |_| async { Ok(started.elapsed()) },
        )
        .await;

        offering.await.unwrap();
        assert_eq!(at, direct_target(PUBLIC_CANDIDATE));
        assert_eq!(proved, LAST_PROBE + FIRST_PROBE);
    }
}
