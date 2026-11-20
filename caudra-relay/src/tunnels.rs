//! The devices online right now, by name and by QUIC route, with the limits their streams and
//! flows share.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use caudra_connect::{PacketSender, RelayTunnel, label::LabelHash, quic::Route as QuicRoute};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{config::Limits, splice::TokenBucket, throttle::Slots};

/// Past this many devices with a bandwidth bucket, inserting one first drops the buckets of
/// offline devices that have refilled.
const MAX_RETAINED_BUCKETS: usize = 64 * 1024;

/// What the router needs to send a client to a device.
#[derive(Clone)]
pub struct Route {
    /// The device's name in its address.
    pub name: String,
    pub device: String,
    /// The hash a client's label must match, none for a device without a label, which no
    /// client reaches.
    pub label_hash: Option<LabelHash>,
    pub tunnel: Arc<RelayTunnel>,
    /// Client QUIC packets to the device.
    pub packets: PacketSender,
    /// The prefix of the device's QUIC connection IDs, none while no UDP port serves or another
    /// device holds it.
    pub quic_route: Option<Arc<QuicRouteClaim>>,
    pub streams: Arc<Semaphore>,
    /// Streams per client address.
    pub clients: Arc<Slots>,
    pub bucket: Arc<TokenBucket>,
}

struct Online {
    route: Route,
    generation: u64,
    kicked: CancellationToken,
}

/// Identifies one registration, so a replaced tunnel cannot remove its successor.
pub struct Registration {
    pub generation: u64,
    pub kicked: CancellationToken,
    pub tunnel: Arc<RelayTunnel>,
}

type Claims = Arc<Mutex<HashMap<QuicRoute, (String, Weak<QuicRouteClaim>)>>>;

/// One device's hold on a QUIC route, taken before the device hears of the route and kept by
/// its tunnel and every client flow that still uses the route. No other device takes the route
/// while any of them holds it.
pub struct QuicRouteClaim {
    route: QuicRoute,
    claims: Claims,
}

impl QuicRouteClaim {
    pub fn route(&self) -> &QuicRoute {
        &self.route
    }
}

impl Drop for QuicRouteClaim {
    fn drop(&mut self) {
        let mut claims = self.claims.lock().unwrap_or_else(PoisonError::into_inner);
        if claims
            .get(&self.route)
            .is_some_and(|(_, claim)| claim.strong_count() == 0)
        {
            claims.remove(&self.route);
        }
    }
}

#[derive(Default)]
struct Devices {
    by_name: HashMap<String, Online>,
    /// The name of the device each QUIC route leads to.
    by_route: HashMap<QuicRoute, String>,
}

impl Devices {
    fn take(&mut self, name: &str) -> Option<Online> {
        let online = self.by_name.remove(name)?;
        if let Some(claim) = &online.route.quic_route
            && self
                .by_route
                .get(claim.route())
                .is_some_and(|held| held == name)
        {
            self.by_route.remove(claim.route());
        }
        Some(online)
    }
}

#[derive(Default)]
pub struct Tunnels {
    online: Mutex<Devices>,
    /// Bandwidth buckets by device id, kept while they owe anything after the device went
    /// offline, so reconnecting never grants a fresh burst.
    buckets: Mutex<HashMap<String, Arc<TokenBucket>>>,
    quic_routes: Claims,
    generations: AtomicU64,
    inserted: Notify,
}

impl Tunnels {
    fn online(&self) -> MutexGuard<'_, Devices> {
        self.online.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Claims `route` for `device`, unless another device holds it. Another device's claim is
    /// never upgraded here: dropping the last hold on it locks the claims this holds.
    pub fn claim_quic_route(&self, route: QuicRoute, device: &str) -> Option<Arc<QuicRouteClaim>> {
        let mut claims = self
            .quic_routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((holder, claim)) = claims.get(&route) {
            if holder != device {
                if claim.strong_count() > 0 {
                    return None;
                }
            } else if let Some(claim) = claim.upgrade() {
                return Some(claim);
            }
        }
        let claim = Arc::new(QuicRouteClaim {
            route: route.clone(),
            claims: Arc::clone(&self.quic_routes),
        });
        claims.insert(route, (device.to_owned(), Arc::downgrade(&claim)));
        Some(claim)
    }

    /// Puts the device online, closing any older tunnel it still had. The device's bandwidth
    /// bucket carries over, so reconnecting does not refill it.
    pub fn insert(
        &self,
        name: String,
        device: String,
        label_hash: Option<LabelHash>,
        quic_route: Option<Arc<QuicRouteClaim>>,
        tunnel: RelayTunnel,
        limits: &Limits,
    ) -> Registration {
        let generation = self.generations.fetch_add(1, Ordering::Relaxed);
        let packets = tunnel.packet_sender();
        let tunnel = Arc::new(tunnel);
        let kicked = CancellationToken::new();
        let bucket = self.bucket(&device, limits.bandwidth_per_device);
        let mut online = self.online();
        let route = Route {
            name: name.clone(),
            device,
            label_hash,
            tunnel: Arc::clone(&tunnel),
            packets,
            quic_route: quic_route.clone(),
            streams: Arc::new(Semaphore::new(limits.streams_per_device)),
            clients: Slots::new(limits.streams_per_client),
            bucket,
        };
        if let Some(replaced) = online.take(&name) {
            replaced.kicked.cancel();
        }
        if let Some(claim) = quic_route {
            online.by_route.insert(claim.route().clone(), name.clone());
        }
        online.by_name.insert(
            name,
            Online {
                route,
                generation,
                kicked: kicked.clone(),
            },
        );
        drop(online);
        self.inserted.notify_waiters();
        Registration {
            generation,
            kicked,
            tunnel,
        }
    }

    fn bucket(&self, device: &str, rate: u64) -> Arc<TokenBucket> {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.len() >= MAX_RETAINED_BUCKETS && !buckets.contains_key(device) {
            retain_owing(&mut buckets);
        }
        Arc::clone(
            buckets
                .entry(device.to_owned())
                .or_insert_with(|| Arc::new(TokenBucket::new(rate))),
        )
    }

    /// Drops the buckets of offline devices that have refilled, which a fresh one equals.
    pub fn sweep_buckets(&self) {
        retain_owing(&mut self.buckets.lock().unwrap_or_else(PoisonError::into_inner));
    }

    pub fn remove(&self, name: &str, generation: u64) {
        let mut online = self.online();
        if online
            .by_name
            .get(name)
            .is_some_and(|entry| entry.generation == generation)
        {
            online.take(name);
        }
    }

    /// Makes every later client of `name` match `label_hash`. Streams already open keep going,
    /// and the device answers only requests for its current address on them.
    pub fn relabel(&self, name: &str, label_hash: Option<LabelHash>) {
        if let Some(entry) = self.online().by_name.get_mut(name) {
            entry.route.label_hash = label_hash;
        }
    }

    pub fn kick(&self, name: &str) {
        if let Some(entry) = self.online().take(name) {
            entry.kicked.cancel();
        }
    }

    pub fn kick_all(&self) {
        let mut online = self.online();
        online.by_route.clear();
        for (_, entry) in online.by_name.drain() {
            entry.kicked.cancel();
        }
    }

    /// Resolves once `name` is online. The device hears `Ready` just before the relay
    /// registers its tunnel, so tests wait here before they dial it.
    #[cfg(debug_assertions)]
    pub async fn online_soon(&self, name: &str) {
        loop {
            let inserted = self.inserted.notified();
            if self.online().by_name.contains_key(name) {
                return;
            }
            inserted.await;
        }
    }

    pub fn route(&self, name: &str) -> Option<Route> {
        self.online()
            .by_name
            .get(name)
            .map(|entry| entry.route.clone())
    }

    /// The online device `route` leads to.
    pub fn by_quic_route(&self, route: &QuicRoute) -> Option<Route> {
        let online = self.online();
        let name = online.by_route.get(route)?;
        online.by_name.get(name).map(|entry| entry.route.clone())
    }

    pub fn devices(&self) -> Vec<String> {
        self.online()
            .by_name
            .values()
            .map(|entry| entry.route.device.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.online().by_name.len()
    }
}

/// Keeps the buckets a route or a stream still holds and those that still owe.
fn retain_owing(buckets: &mut HashMap<String, Arc<TokenBucket>>) {
    buckets.retain(|_, bucket| Arc::strong_count(bucket) > 1 || !bucket.is_full());
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use caudra_connect::{
        DeviceKey, RelayTunnel,
        quic::{ROUTE_LEN, Route as QuicRoute},
        testing::memory_tunnel,
        wire::Ready,
    };
    use tokio::time::advance;

    use super::Tunnels;
    use crate::config::Limits;

    const NAME: &str = "quiet-otter-7f3k";
    const HOST: &str = "quiet-otter-7f3k.d.test";
    const DEVICE: &str = "device-id";
    const OTHER_DEVICE: &str = "other-device-id";
    const REFILL: Duration = Duration::from_secs(1);
    const ROUTE: QuicRoute = QuicRoute([0x7e; ROUTE_LEN]);

    async fn relay_tunnel() -> RelayTunnel {
        let key = DeviceKey::generate().unwrap();
        let (_, relay) = memory_tunnel(&key, Ready::new(NAME.into(), HOST.into()))
            .await
            .unwrap();
        relay
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnecting_device_keeps_its_bandwidth_bucket_until_it_refills() {
        let (first_tunnel, second_tunnel) = (relay_tunnel().await, relay_tunnel().await);
        let tunnels = Tunnels::default();
        let limits = Limits::default();
        let first = tunnels.insert(
            NAME.into(),
            DEVICE.into(),
            None,
            None,
            first_tunnel,
            &limits,
        );
        let drained = tunnels.route(NAME).unwrap().bucket;
        drained
            .take(usize::try_from(limits.bandwidth_per_device).unwrap())
            .await;
        tunnels.remove(NAME, first.generation);
        tunnels.sweep_buckets();

        let second = tunnels.insert(
            NAME.into(),
            DEVICE.into(),
            None,
            None,
            second_tunnel,
            &limits,
        );
        assert!(Arc::ptr_eq(&tunnels.route(NAME).unwrap().bucket, &drained));
        drop(drained);
        tunnels.remove(NAME, second.generation);
        advance(REFILL).await;
        tunnels.sweep_buckets();
        assert!(tunnels.buckets.lock().unwrap().is_empty());
    }

    #[test]
    fn a_quic_route_refused_to_another_device_is_its_once_the_last_holder_drops() {
        let tunnels = Tunnels::default();
        let held = tunnels.claim_quic_route(ROUTE, DEVICE).unwrap();

        assert!(tunnels.claim_quic_route(ROUTE, OTHER_DEVICE).is_none());
        drop(held);
        let claimed = tunnels.claim_quic_route(ROUTE, OTHER_DEVICE).unwrap();
        assert!(tunnels.claim_quic_route(ROUTE, DEVICE).is_none());
        drop(claimed);
        assert!(tunnels.quic_routes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_quic_route_is_one_device_s_until_nothing_holds_it() {
        let tunnels = Tunnels::default();
        let limits = Limits::default();
        let claim = tunnels.claim_quic_route(ROUTE, DEVICE).unwrap();
        let first = tunnels.insert(
            NAME.into(),
            DEVICE.into(),
            None,
            Some(Arc::clone(&claim)),
            relay_tunnel().await,
            &limits,
        );
        let held_by_a_flow = tunnels.by_quic_route(&ROUTE).unwrap().quic_route;

        assert_eq!(tunnels.by_quic_route(&ROUTE).unwrap().device, DEVICE);
        assert!(tunnels.claim_quic_route(ROUTE, OTHER_DEVICE).is_none());
        let again = tunnels.claim_quic_route(ROUTE, DEVICE).unwrap();
        assert!(Arc::ptr_eq(&again, &claim));
        drop((claim, again));
        tunnels.remove(NAME, first.generation);
        assert!(tunnels.by_quic_route(&ROUTE).is_none());
        assert!(tunnels.claim_quic_route(ROUTE, OTHER_DEVICE).is_none());
        drop(held_by_a_flow);
        assert!(tunnels.claim_quic_route(ROUTE, OTHER_DEVICE).is_some());
    }
}
