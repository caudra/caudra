//! While a node links to a hub through its connect address, it probes the
//! hub's direct and Tailscale addresses now and then, and moves the link to
//! the first that takes a handshake, so a laptop back on the hub's network
//! leaves the relay without waiting for its link to fail.

use std::time::Duration;

use caudra_link::{AddressKind, HubAddress, HubPin, HubPins, LinkError};
use caudra_proxy::ProxyRoute;
use tokio::time;
use url::Url;

use super::dial::LinkStore;
use super::quic;

/// How long after a link through a connect address its first probe runs.
pub(super) const FIRST_PROBE: Duration = Duration::from_secs(5);
/// The wait after the first failed probe, which doubles after each failure.
const PROBE_AFTER_FAILURE: Duration = Duration::from_secs(30);
const LAST_PROBE: Duration = Duration::from_secs(10 * 60);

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

/// The addresses of `pin` a probe tries, in the order the hub listed them:
/// its direct and Tailscale ones, less any an HTTP proxy that `route` picks
/// would carry, since a probe would bypass it.
pub(super) fn candidates(pin: &HubPin, route: impl Fn(&Url) -> ProxyRoute) -> Vec<HubAddress> {
    pin.addresses
        .iter()
        .filter(|address| {
            address.kind != AddressKind::Connect
                && Url::parse(&address.url).is_ok_and(|url| !quic::proxied_by(&url, &route))
        })
        .cloned()
        .collect()
}

/// Probes the [`candidates`] of hub `id`'s pin in `store`, with `route`
/// picking proxies, as `schedule` says, until `attempt` proves a link at
/// one: that link and the address. A hub that lists none is probed once it
/// lists some, and a change to what it lists starts the schedule again.
pub(super) async fn probe<T, F>(
    store: &LinkStore,
    id: &str,
    schedule: &mut ProbeSchedule,
    route: impl Fn(&Url) -> ProxyRoute,
    mut attempt: impl FnMut(HubAddress) -> F,
) -> (T, HubAddress)
where
    F: Future<Output = Result<T, LinkError>>,
{
    let mut saved = store.pins_saved();
    let mut known = Vec::new();
    loop {
        saved.borrow_and_update();
        let listed = match store.load_pin(id).await {
            Ok(pin) => pin.map(|pin| candidates(&pin, &route)).unwrap_or_default(),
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
        }
        tracing::debug!(
            hub = id,
            addresses = known.len(),
            "probing the direct addresses of a hub"
        );
        for address in &known {
            match attempt(address.clone()).await {
                Ok(proved) => return (proved, address.clone()),
                Err(error) => tracing::debug!(
                    hub = id,
                    url = address.url,
                    kind = ?address.kind,
                    %error,
                    "a probe did not link to a hub"
                ),
            }
        }
        schedule.failed();
        tracing::debug!(hub = id, next = ?schedule.wait(), "no direct address of a hub took a link");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use caudra_link::{
        AddressKind, CloseCode, HubAddress, HubPin, HubPins, LinkError, NodeIdentity, TrustState,
    };
    use caudra_proxy::{ProxyEnv, ProxyRoute};
    use test_case::test_case;
    use tokio::time::{self, Instant};

    use super::{FIRST_PROBE, LAST_PROBE, PROBE_AFTER_FAILURE, ProbeSchedule, candidates, probe};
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

        let tried = candidates(&pin(addresses), |url| env.route(url));

        assert_eq!(tried, expected);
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

        assert_eq!((proved, at), (PROVED, direct()));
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
            |_| ProxyRoute::direct(),
            |_| async { Ok(started.elapsed()) },
        )
        .await;

        listing.await.unwrap();
        assert_eq!(at.url, OTHER_DIRECT);
        assert_eq!(proved, LAST_PROBE + FIRST_PROBE);
    }
}
