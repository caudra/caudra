//! While a node links to a hub through its connect address, it probes the
//! hub's direct and Tailscale addresses now and then, then the candidates of
//! the hub's direct endpoint, then, over a link through the relay on QUIC,
//! a punch through both ends' NATs toward those candidates, and moves the
//! link to the first that takes a handshake, so a laptop back on the hub's
//! network leaves the relay without waiting for its link to fail. A node
//! linked over TCP to the hub's Tailscale or LAN address probes only the
//! hub's direct endpoint at that same address, to move the link to QUIC.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_link::control::{Counter, DirectCandidate, DirectVia, MAX_DIRECT_CANDIDATES, PunchKey};
use caudra_link::{AddressKind, CloseCode, HubAddress, HubPin, HubPins, LinkError};
use caudra_proxy::ProxyRoute;
use tokio::sync::{oneshot, watch};
use tokio::time;
use url::Url;

use super::controls::LinkPath;
use super::dial::LinkStore;
use super::quic::{self, LinkTransport};

/// How long after a link that probes its first probe runs.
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

/// A hub's answer to a punch request: the round's key, where the hub saw
/// the link arrive from, if it said, the candidates to punch toward, and how
/// long after it the hub starts punching.
#[derive(Debug)]
pub(super) struct PunchOffer {
    pub(super) key: PunchKey,
    pub(super) seen: Option<SocketAddr>,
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
    /// hub, gathering first at `relay`, the connect address the link went
    /// through.
    Punch { url: Url, relay: Url },
    /// A candidate of the hub's direct endpoint on the tailnet or local
    /// network `path` names, over QUIC to `address` with `url` naming the
    /// hub.
    Nearby {
        url: Url,
        address: SocketAddr,
        path: LinkPath,
    },
}

/// What the link a probe would replace runs over, which decides what the
/// probe tries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Probing {
    /// The hub's connect address, through the relay.
    Relay,
    /// TCP to the hub's address at `ip` on the tailnet or local network
    /// `path` names.
    Nearby { path: LinkPath, ip: IpAddr },
}

impl Probing {
    /// What a link across `path` over `transport`, dialed at `ip` when its
    /// address named one, probes from: one through the relay, or one off
    /// QUIC to a Tailscale or LAN address. `None` for any other, which
    /// never probes.
    pub(super) fn of(
        path: LinkPath,
        transport: Option<LinkTransport>,
        ip: Option<IpAddr>,
    ) -> Option<Self> {
        match (path, ip) {
            (LinkPath::Relay, _) => Some(Self::Relay),
            (LinkPath::Tailscale | LinkPath::Lan, Some(ip))
                if transport != Some(LinkTransport::Quic) =>
            {
                Some(Self::Nearby { path, ip })
            }
            _ => None,
        }
    }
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

/// What a probe of hub `pin` from a link `probing` runs over tries, in turn,
/// less any an HTTP proxy that `route` picks would carry, since a probe
/// would bypass it. Through the relay: the hub's direct and Tailscale
/// addresses in the order it listed them, then the IPv6 and then the public
/// candidates of what it `offered`, then, if the link can `punch`, a punch
/// toward those candidates. Over TCP to a nearby address: the candidate it
/// `offered` on the same network at the same IP, and nothing else, so the
/// link never leaves that network.
pub(super) fn candidates(
    pin: &HubPin,
    offered: Option<&DirectOffer>,
    probing: &Probing,
    punch: bool,
    route: impl Fn(&Url) -> ProxyRoute,
) -> Vec<Target> {
    match probing {
        Probing::Relay => off_the_relay(pin, offered, punch, route),
        Probing::Nearby { path, ip } => nearby(pin, offered, *path, *ip, route)
            .into_iter()
            .collect(),
    }
}

/// The candidate among what hub `pin` `offered` on the tailnet or local
/// network `path` names whose IP is `ip`, over QUIC to the hub's direct
/// endpoint as [`direct_url`] names it.
fn nearby(
    pin: &HubPin,
    offered: Option<&DirectOffer>,
    path: LinkPath,
    ip: IpAddr,
    route: impl Fn(&Url) -> ProxyRoute,
) -> Option<Target> {
    let offer = offered?;
    let address = offer
        .candidates
        .iter()
        .find(|candidate| {
            nearby_path(candidate.via) == Some(path)
                && candidate.address.ip().to_canonical() == ip.to_canonical()
        })?
        .address;
    Some(Target::Nearby {
        url: direct_url(pin, &offer.server_name, route)?,
        address,
        path,
    })
}

/// The network a candidate offered `via` a tailnet or local network is on.
fn nearby_path(via: DirectVia) -> Option<LinkPath> {
    match via {
        DirectVia::Tailscale => Some(LinkPath::Tailscale),
        DirectVia::Lan => Some(LinkPath::Lan),
        DirectVia::Ipv6 | DirectVia::Public | DirectVia::Unknown => None,
    }
}

/// [`candidates`] from a link through the relay.
fn off_the_relay(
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
        .zip(connect_url(pin))
        .filter(|_| punch)
        .map(|((url, _), relay)| Target::Punch {
            url: url.clone(),
            relay,
        });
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
                .map(|(via, url, address)| match nearby_path(via) {
                    Some(path) => Target::Nearby { url, address, path },
                    None => Target::Direct { url, address },
                }),
        )
        .chain(punched)
        .collect()
}

/// The URL a dial to the direct endpoint of hub `pin` opens: its connect
/// address at `server_name`, unless an HTTP proxy that `route` picks
/// carries what goes there.
fn direct_url(pin: &HubPin, server_name: &str, route: impl Fn(&Url) -> ProxyRoute) -> Option<Url> {
    let mut url = connect_url(pin)?;
    url.set_host(Some(server_name)).ok()?;
    (!quic::proxied_by(&url, route)).then_some(url)
}

/// The connect address hub `pin` lists, if any.
fn connect_url(pin: &HubPin) -> Option<Url> {
    let connect = pin
        .addresses
        .iter()
        .find(|address| address.kind == AddressKind::Connect)?;
    Url::parse(&connect.url).ok()
}

/// Probes the [`candidates`] of hub `id`'s pin and offer in `store` from a
/// link `probing` runs over, with `route` picking proxies, as `schedule`
/// says, until `attempt` proves a link at one: that link and the target. A
/// hub that lists none is probed once it lists or offers some, and a change
/// to what it lists or offers starts the schedule again. Each probe punches
/// too while `punches` has rounds left, each taking one.
pub(super) async fn probe<T, F>(
    store: &LinkStore,
    id: &str,
    probing: &Probing,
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
                .map(|pin| candidates(&pin, offer.as_ref(), probing, punch, &route))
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
            ?probing,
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
    use std::net::{IpAddr, SocketAddr};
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
        Probing, Target, candidates, probe,
    };
    use crate::link::controls::LinkPath;
    use crate::link::dial::LinkStore;
    use crate::link::quic::LinkTransport;
    use crate::test_server::private_dir;

    const HUB: &str = "hub";
    const CONNECT: &str = "wss://quiet-otter.eu.d.caudra.net/link";
    const DIRECT: &str = "ws://192.168.1.2:4096/link";
    const OTHER_DIRECT: &str = "ws://192.168.1.3:4096/link";
    const TAILNET: &str = "ws://100.64.0.1:4096/link";
    const PROXY: &str = "http://127.0.0.1:3128";
    const HTTPS_PROXY: &str = "HTTPS_PROXY";
    const NO_PROXY: &str = "NO_PROXY";
    const DIRECT_HOST: &str = "192.168.1.2";
    const MAPPED_DIRECT_HOST: &str = "::ffff:192.168.1.2";
    const OTHER_DIRECT_HOST: &str = "192.168.1.3";
    const TAILSCALE_HOST: &str = "100.64.0.1";
    const PROVED: &str = "proved";
    /// The connect host the hub names its direct endpoint by, with its label.
    const SERVER_NAME: &str = "studio.quiet-otter.eu.d.caudra.net";
    const DIRECT_URL: &str = "wss://studio.quiet-otter.eu.d.caudra.net/link";
    const IPV6_CANDIDATE: &str = "[2001:db8:1::22]:41641";
    const PUBLIC_CANDIDATE: &str = "203.0.113.7:51234";
    const LATER_CANDIDATE: &str = "198.51.100.4:41641";
    const LAN_CANDIDATE: &str = "192.168.1.2:41641";
    const TAILSCALE_CANDIDATE: &str = "100.64.0.1:41641";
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
            removed_at: None,
            management: Default::default(),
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

        let tried = candidates(&pin(addresses), None, &Probing::Relay, false, |url| {
            env.route(url)
        });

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

    fn nearby_target(address: &str, path: LinkPath) -> Target {
        Target::Nearby {
            url: DIRECT_URL.parse().unwrap(),
            address: address.parse().unwrap(),
            path,
        }
    }

    #[test_case(None, None, vec![Target::Listed(direct()), direct_target(IPV6_CANDIDATE), direct_target(PUBLIC_CANDIDATE), nearby_target(TAILSCALE_CANDIDATE, LinkPath::Tailscale), nearby_target(LAN_CANDIDATE, LinkPath::Lan)] ; "listed_then_ipv6_then_public_then_nearby")]
    #[test_case(Some(PROXY), None, vec![] ; "all_through_a_proxy")]
    #[test_case(Some(PROXY), Some(SERVER_NAME), vec![direct_target(IPV6_CANDIDATE), direct_target(PUBLIC_CANDIDATE), nearby_target(TAILSCALE_CANDIDATE, LinkPath::Tailscale), nearby_target(LAN_CANDIDATE, LinkPath::Lan)] ; "bypassing_the_proxy_for_the_hubs_name")]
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
            candidate(LAN_CANDIDATE, DirectVia::Lan),
            candidate(PUBLIC_CANDIDATE, DirectVia::Public),
            candidate(LATER_CANDIDATE, DirectVia::Unknown),
            candidate(TAILSCALE_CANDIDATE, DirectVia::Tailscale),
            candidate(IPV6_CANDIDATE, DirectVia::Ipv6),
        ]);

        let tried = candidates(
            &pin(vec![connect(), direct()]),
            Some(&offered),
            &Probing::Relay,
            false,
            |url| env.route(url),
        );

        assert_eq!(tried, expected);
    }

    fn nearby_offer() -> DirectOffer {
        offer(vec![
            candidate(PUBLIC_CANDIDATE, DirectVia::Public),
            candidate(TAILSCALE_CANDIDATE, DirectVia::Tailscale),
            candidate(LAN_CANDIDATE, DirectVia::Lan),
        ])
    }

    fn nearby_probing(path: LinkPath, ip: &str) -> Probing {
        Probing::Nearby {
            path,
            ip: ip.parse().unwrap(),
        }
    }

    #[test_case(Some(nearby_offer()), LinkPath::Lan, DIRECT_HOST, vec![nearby_target(LAN_CANDIDATE, LinkPath::Lan)] ; "lan_ip_match")]
    #[test_case(Some(nearby_offer()), LinkPath::Tailscale, TAILSCALE_HOST, vec![nearby_target(TAILSCALE_CANDIDATE, LinkPath::Tailscale)] ; "tailscale_ip_match")]
    #[test_case(Some(nearby_offer()), LinkPath::Lan, MAPPED_DIRECT_HOST, vec![nearby_target(LAN_CANDIDATE, LinkPath::Lan)] ; "mapped_ip_match")]
    #[test_case(Some(nearby_offer()), LinkPath::Lan, OTHER_DIRECT_HOST, vec![] ; "ip_mismatch")]
    #[test_case(Some(nearby_offer()), LinkPath::Tailscale, DIRECT_HOST, vec![] ; "via_mismatch")]
    #[test_case(Some(offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)])), LinkPath::Lan, DIRECT_HOST, vec![] ; "no_nearby_candidates")]
    #[test_case(None, LinkPath::Lan, DIRECT_HOST, vec![] ; "no_offer")]
    fn a_link_over_tcp_to_a_nearby_address_probes_only_the_candidate_at_its_ip(
        offered: Option<DirectOffer>,
        path: LinkPath,
        ip: &str,
        expected: Vec<Target>,
    ) {
        let tried = candidates(
            &pin(vec![connect(), direct(), tailnet()]),
            offered.as_ref(),
            &nearby_probing(path, ip),
            true,
            |_| ProxyRoute::direct(),
        );

        assert_eq!(tried, expected);
    }

    #[test_case(LinkPath::Relay, Some(LinkTransport::Quic), None, Some(Probing::Relay) ; "relay")]
    #[test_case(LinkPath::Lan, None, Some(DIRECT_HOST), Some(nearby_probing(LinkPath::Lan, DIRECT_HOST)) ; "lan_over_tcp")]
    #[test_case(LinkPath::Tailscale, None, Some(TAILSCALE_HOST), Some(nearby_probing(LinkPath::Tailscale, TAILSCALE_HOST)) ; "tailscale_over_tcp")]
    #[test_case(LinkPath::Lan, Some(LinkTransport::Quic), Some(DIRECT_HOST), None ; "lan_over_quic")]
    #[test_case(LinkPath::Lan, None, None, None ; "lan_by_name")]
    #[test_case(LinkPath::Direct, None, Some(DIRECT_HOST), None ; "direct")]
    #[test_case(LinkPath::Local, None, None, None ; "local")]
    fn a_link_probes_from_the_relay_or_off_quic_on_a_nearby_address(
        path: LinkPath,
        transport: Option<LinkTransport>,
        ip: Option<&str>,
        expected: Option<Probing>,
    ) {
        let ip = ip.map(|ip| ip.parse::<IpAddr>().unwrap());

        assert_eq!(Probing::of(path, transport, ip), expected);
    }

    fn punch_target() -> Target {
        Target::Punch {
            url: DIRECT_URL.parse().unwrap(),
            relay: CONNECT.parse().unwrap(),
        }
    }

    #[test_case(true, vec![direct_target(PUBLIC_CANDIDATE), punch_target()] ; "punches_last")]
    #[test_case(false, vec![direct_target(PUBLIC_CANDIDATE)] ; "never_punches_unless_it_may")]
    fn probes_punch_after_dialing_each_candidate(punch: bool, expected: Vec<Target>) {
        let offered = offer(vec![candidate(PUBLIC_CANDIDATE, DirectVia::Public)]);

        let tried = candidates(
            &pin(vec![connect()]),
            Some(&offered),
            &Probing::Relay,
            punch,
            |_| ProxyRoute::direct(),
        );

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
            &Probing::Relay,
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

        let tried = candidates(
            &pin(vec![direct()]),
            Some(&offered),
            &Probing::Relay,
            false,
            |_| ProxyRoute::direct(),
        );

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

    #[test_case(None, Probing::Relay, Target::Listed(direct()) ; "through_the_relay")]
    #[test_case(Some(nearby_offer()), nearby_probing(LinkPath::Lan, DIRECT_HOST), nearby_target(LAN_CANDIDATE, LinkPath::Lan) ; "over_tcp_on_the_lan")]
    #[tokio::test(start_paused = true)]
    async fn a_node_probes_again_later_after_each_failure(
        offered: Option<DirectOffer>,
        probing: Probing,
        expected: Target,
    ) {
        let (store, _state) = store_listing(vec![connect(), direct()]).await;
        if let Some(offered) = offered {
            store.direct_offers().keep(HUB, offered);
        }
        let started = Instant::now();
        let tries = Mutex::new(Vec::new());
        let mut schedule = ProbeSchedule::new(FIRST_PROBE);

        let (proved, at) = probe(
            &store,
            HUB,
            &probing,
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

        assert_eq!((proved, at), (PROVED, expected));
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
            &Probing::Relay,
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
            &Probing::Relay,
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
