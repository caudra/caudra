//! The routes each signed-in device reaches the hub over: those its sockets
//! and event streams hold open now, and the one its latest request came
//! over. Kept in memory only, so a restarted server knows none.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

use crate::auth::Principal;
use crate::devices::DeviceId;
use crate::route::{Route, RoutePath};

pub(crate) struct DeviceRoutes {
    shared: Arc<Shared>,
}

struct Shared {
    held: Mutex<Held>,
    /// The devices list's clock, moved when a device's open routes change.
    clock: Arc<watch::Sender<u64>>,
}

#[derive(Default)]
struct Held {
    open: HashMap<DeviceId, Vec<Route>>,
    last: HashMap<DeviceId, Route>,
}

/// A route a device holds open until this drops.
#[must_use]
pub(crate) struct OpenRoute {
    shared: Arc<Shared>,
    device: DeviceId,
    route: Route,
}

impl Shared {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.clock.send_modify(|clock| *clock += 1);
    }
}

impl Drop for OpenRoute {
    fn drop(&mut self) {
        let mut held = self.shared.held();
        let Some(open) = held.open.get_mut(&self.device) else {
            return;
        };
        if let Some(index) = open.iter().position(|route| *route == self.route) {
            open.swap_remove(index);
        }
        let still_open = open.iter().any(|route| route.key() == self.route.key());
        if open.is_empty() {
            held.open.remove(&self.device);
        }
        drop(held);
        if !still_open {
            self.shared.changed();
        }
    }
}

impl DeviceRoutes {
    pub(crate) fn new(clock: Arc<watch::Sender<u64>>) -> Self {
        Self {
            shared: Arc::new(Shared {
                held: Mutex::default(),
                clock,
            }),
        }
    }

    /// Notes `route` as the latest a device's request came over.
    pub(crate) fn seen(&self, principal: &Principal, route: Route) {
        if let Principal::Device(device) = principal {
            self.shared.held().last.insert(device.clone(), route);
        }
    }

    /// Holds `route` open for `principal` while the guard lives, when the
    /// principal is a device.
    pub(crate) fn open(&self, principal: &Principal, route: Route) -> Option<OpenRoute> {
        let Principal::Device(device) = principal else {
            return None;
        };
        let mut held = self.shared.held();
        held.last.insert(device.clone(), route.clone());
        let open = held.open.entry(device.clone()).or_default();
        let new = !open.iter().any(|known| known.key() == route.key());
        open.push(route.clone());
        drop(held);
        if new {
            self.shared.changed();
        }
        Some(OpenRoute {
            shared: Arc::clone(&self.shared),
            device: device.clone(),
            route,
        })
    }

    /// The best route each device holds open now.
    pub(crate) fn best_paths(&self) -> Vec<RoutePath> {
        self.shared
            .held()
            .open
            .values()
            .filter_map(|routes| routes.iter().map(|route| route.path).min())
            .collect()
    }

    /// The routes `device` holds open, one for each way, best first and each
    /// the longest held of its way, and the route of its latest request.
    pub(crate) fn of(&self, device: &DeviceId) -> (Vec<Route>, Option<Route>) {
        let held = self.shared.held();
        let mut open = held.open.get(device).cloned().unwrap_or_default();
        open.sort_by_key(|route| (route.key(), route.since));
        open.dedup_by_key(|route| route.key());
        (open, held.last.get(device).cloned())
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use http::Version;
    use test_case::test_case;

    use super::*;
    use crate::auth::HubCaller;
    use crate::route::{RouteTransport, classify};
    use crate::{ConnectPath, Ingress, Peer, Tailnet};

    const EARLIER: u64 = 1_700_000_000_000;
    const LATER: u64 = EARLIER + 1;
    const LAN: &str = "192.168.1.20:50000";
    const TAILNET: &str = "100.101.102.103:50000";
    const LOOPBACK: &str = "127.0.0.1:50000";
    const RELAY: &str = "203.0.113.9:443";
    const DEVICE_ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const OTHER_DEVICE_ID: &str = "BBBBBBBBBBBBBBBBBBBBBA";
    const CLOCK_STILL: &str = "a new way to the hub did not move the devices clock";

    struct Fixture {
        routes: DeviceRoutes,
        clock: watch::Receiver<u64>,
        device: Principal,
    }

    impl Fixture {
        fn new() -> Self {
            let clock = Arc::new(watch::Sender::new(0));
            Self {
                clock: clock.subscribe(),
                routes: DeviceRoutes::new(clock),
                device: Principal::Device(DeviceId::try_from(DEVICE_ID.to_owned()).unwrap()),
            }
        }

        fn id(&self) -> &DeviceId {
            let Principal::Device(id) = &self.device else {
                unreachable!()
            };
            id
        }

        fn moved(&mut self) -> bool {
            self.clock.has_changed().unwrap() && {
                self.clock.mark_unchanged();
                true
            }
        }
    }

    fn route(addr: &str, tailnet: bool, ingress: Ingress, version: Version, since: u64) -> Route {
        let addr: SocketAddr = addr.parse().unwrap();
        classify(
            &Peer::from(addr),
            Tailnet(tailnet),
            ingress,
            ConnectPath::Relayed,
            version,
            since,
        )
    }

    fn lan(since: u64) -> Route {
        route(LAN, false, Ingress::Direct, Version::HTTP_11, since)
    }

    fn relay(version: Version) -> Route {
        route(RELAY, false, Ingress::Connect, version, EARLIER)
    }

    #[test]
    fn open_routes_are_listed_best_first() {
        let fixture = Fixture::new();
        let _held = [
            relay(Version::HTTP_3),
            relay(Version::HTTP_2),
            route(TAILNET, true, Ingress::Direct, Version::HTTP_11, EARLIER),
            lan(EARLIER),
            route(LOOPBACK, false, Ingress::Direct, Version::HTTP_11, EARLIER),
        ]
        .map(|route| fixture.routes.open(&fixture.device, route));

        let (open, _) = fixture.routes.of(fixture.id());

        assert_eq!(
            open.iter()
                .map(|route| (route.path, route.transport))
                .collect::<Vec<_>>(),
            [
                (RoutePath::Local, RouteTransport::Tcp),
                (RoutePath::Lan, RouteTransport::Tcp),
                (RoutePath::Tailscale, RouteTransport::Tcp),
                (RoutePath::Relay, RouteTransport::Quic),
                (RoutePath::Relay, RouteTransport::Tcp),
            ]
        );
    }

    #[test]
    fn one_way_held_twice_is_listed_once_from_its_first_opening() {
        let fixture = Fixture::new();
        let _later = fixture.routes.open(&fixture.device, lan(LATER));
        let _earlier = fixture.routes.open(&fixture.device, lan(EARLIER));

        let (open, _) = fixture.routes.of(fixture.id());

        assert_eq!(open, [lan(EARLIER)]);
    }

    #[test]
    fn closed_route_leaves_the_last_route() {
        let fixture = Fixture::new();
        drop(fixture.routes.open(&fixture.device, lan(EARLIER)));

        assert_eq!(
            fixture.routes.of(fixture.id()),
            (Vec::new(), Some(lan(EARLIER)))
        );
    }

    #[test]
    fn clock_moves_only_when_a_way_opens_or_closes() {
        let mut fixture = Fixture::new();

        let first = fixture.routes.open(&fixture.device, lan(EARLIER));
        assert!(fixture.moved(), "{CLOCK_STILL}");
        let second = fixture.routes.open(&fixture.device, lan(LATER));
        assert!(!fixture.moved());
        drop(first);
        assert!(!fixture.moved());
        drop(second);
        assert!(fixture.moved());
    }

    #[test]
    fn latest_request_is_the_last_route() {
        let fixture = Fixture::new();
        fixture.routes.seen(&fixture.device, lan(EARLIER));
        fixture.routes.seen(&fixture.device, relay(Version::HTTP_3));

        assert_eq!(
            fixture.routes.of(fixture.id()),
            (Vec::new(), Some(relay(Version::HTTP_3)))
        );
    }

    #[test]
    fn best_paths_name_each_device_once_by_its_best_open_route() {
        let fixture = Fixture::new();
        let other = Principal::Device(DeviceId::try_from(OTHER_DEVICE_ID.to_owned()).unwrap());
        let _held = [
            (&fixture.device, relay(Version::HTTP_3)),
            (&fixture.device, lan(EARLIER)),
            (&other, relay(Version::HTTP_2)),
        ]
        .map(|(device, route)| fixture.routes.open(device, route));
        fixture.routes.seen(&other, lan(LATER));

        let mut paths = fixture.routes.best_paths();
        paths.sort();

        assert_eq!(paths, [RoutePath::Lan, RoutePath::Relay]);
    }

    #[test_case(Principal::Cli ; "command_line")]
    #[test_case(Principal::Hub(HubCaller { hub: String::from("hub"), on_behalf_of: None }) ; "hub")]
    fn routes_of_no_device_are_not_kept(principal: Principal) {
        let fixture = Fixture::new();
        fixture.routes.seen(&principal, lan(EARLIER));

        assert!(fixture.routes.open(&principal, lan(EARLIER)).is_none());
        assert!(fixture.routes.shared.held().last.is_empty());
    }
}
