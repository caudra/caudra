//! The devices online right now, by name, with the limits their streams share.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use caudra_connect::{RelayTunnel, label::LabelHash};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{config::Limits, splice::TokenBucket, throttle::Slots};

/// Past this many devices with a bandwidth bucket, inserting one first drops the buckets of
/// offline devices that have refilled.
const MAX_RETAINED_BUCKETS: usize = 64 * 1024;

/// What the router needs to send a client to a device.
#[derive(Clone)]
pub struct Route {
    pub device: String,
    /// The hash a client's label must match, none for a device without a label, which no
    /// client reaches.
    pub label_hash: Option<LabelHash>,
    pub tunnel: Arc<RelayTunnel>,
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

#[derive(Default)]
pub struct Tunnels {
    online: Mutex<HashMap<String, Online>>,
    /// Bandwidth buckets by device id, kept while they owe anything after the device went
    /// offline, so reconnecting never grants a fresh burst.
    buckets: Mutex<HashMap<String, Arc<TokenBucket>>>,
    generations: AtomicU64,
    inserted: Notify,
}

impl Tunnels {
    fn online(&self) -> MutexGuard<'_, HashMap<String, Online>> {
        self.online.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts the device online, closing any older tunnel it still had. The device's bandwidth
    /// bucket carries over, so reconnecting does not refill it.
    pub fn insert(
        &self,
        name: String,
        device: String,
        label_hash: Option<LabelHash>,
        tunnel: RelayTunnel,
        limits: &Limits,
    ) -> Registration {
        let generation = self.generations.fetch_add(1, Ordering::Relaxed);
        let tunnel = Arc::new(tunnel);
        let kicked = CancellationToken::new();
        let bucket = self.bucket(&device, limits.bandwidth_per_device);
        let route = Route {
            device,
            label_hash,
            tunnel: Arc::clone(&tunnel),
            streams: Arc::new(Semaphore::new(limits.streams_per_device)),
            clients: Slots::new(limits.streams_per_client),
            bucket,
        };
        let mut online = self.online();
        let replaced = online.insert(
            name,
            Online {
                route,
                generation,
                kicked: kicked.clone(),
            },
        );
        if let Some(replaced) = replaced {
            replaced.kicked.cancel();
        }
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
            .get(name)
            .is_some_and(|entry| entry.generation == generation)
        {
            online.remove(name);
        }
    }

    /// Makes every later client of `name` match `label_hash`. Streams already open keep going,
    /// and the device answers only requests for its current address on them.
    pub fn relabel(&self, name: &str, label_hash: Option<LabelHash>) {
        if let Some(entry) = self.online().get_mut(name) {
            entry.route.label_hash = label_hash;
        }
    }

    pub fn kick(&self, name: &str) {
        if let Some(entry) = self.online().remove(name) {
            entry.kicked.cancel();
        }
    }

    pub fn kick_all(&self) {
        for (_, entry) in self.online().drain() {
            entry.kicked.cancel();
        }
    }

    /// Resolves once `name` is online. The device hears `Ready` just before the relay
    /// registers its tunnel, so tests wait here before they dial it.
    #[cfg(debug_assertions)]
    pub async fn online_soon(&self, name: &str) {
        loop {
            let inserted = self.inserted.notified();
            if self.online().contains_key(name) {
                return;
            }
            inserted.await;
        }
    }

    pub fn route(&self, name: &str) -> Option<Route> {
        self.online().get(name).map(|entry| entry.route.clone())
    }

    pub fn devices(&self) -> Vec<String> {
        self.online()
            .values()
            .map(|entry| entry.route.device.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.online().len()
    }
}

/// Keeps the buckets a route or a stream still holds and those that still owe.
fn retain_owing(buckets: &mut HashMap<String, Arc<TokenBucket>>) {
    buckets.retain(|_, bucket| Arc::strong_count(bucket) > 1 || !bucket.is_full());
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use caudra_connect::{DeviceKey, RelayTunnel, testing::memory_tunnel, wire::Ready};
    use tokio::time::advance;

    use super::Tunnels;
    use crate::config::Limits;

    const NAME: &str = "quiet-otter-7f3k";
    const HOST: &str = "quiet-otter-7f3k.d.test";
    const DEVICE: &str = "device-id";
    const REFILL: Duration = Duration::from_secs(1);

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
        let first = tunnels.insert(NAME.into(), DEVICE.into(), None, first_tunnel, &limits);
        let drained = tunnels.route(NAME).unwrap().bucket;
        drained
            .take(usize::try_from(limits.bandwidth_per_device).unwrap())
            .await;
        tunnels.remove(NAME, first.generation);
        tunnels.sweep_buckets();

        let second = tunnels.insert(NAME.into(), DEVICE.into(), None, second_tunnel, &limits);
        assert!(Arc::ptr_eq(&tunnels.route(NAME).unwrap().bucket, &drained));
        drop(drained);
        tunnels.remove(NAME, second.generation);
        advance(REFILL).await;
        tunnels.sweep_buckets();
        assert!(tunnels.buckets.lock().unwrap().is_empty());
    }
}
