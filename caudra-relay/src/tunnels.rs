//! The devices online right now, by name, with the limits their streams share.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use caudra_connect::RelayTunnel;
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{config::Limits, splice::TokenBucket};

/// What the router needs to send a client to a device.
#[derive(Clone)]
pub struct Route {
    pub device: String,
    pub tunnel: Arc<RelayTunnel>,
    pub streams: Arc<Semaphore>,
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
    generations: AtomicU64,
    inserted: Notify,
}

impl Tunnels {
    fn online(&self) -> MutexGuard<'_, HashMap<String, Online>> {
        self.online.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts the device online, closing any older tunnel it still had. The bandwidth bucket
    /// carries over, so reconnecting does not refill it.
    pub fn insert(
        &self,
        name: String,
        device: String,
        tunnel: RelayTunnel,
        limits: &Limits,
    ) -> Registration {
        let generation = self.generations.fetch_add(1, Ordering::Relaxed);
        let tunnel = Arc::new(tunnel);
        let kicked = CancellationToken::new();
        let mut online = self.online();
        let bucket = online.get(&name).map_or_else(
            || Arc::new(TokenBucket::new(limits.bandwidth_per_device)),
            |older| Arc::clone(&older.route.bucket),
        );
        let route = Route {
            device,
            tunnel: Arc::clone(&tunnel),
            streams: Arc::new(Semaphore::new(limits.streams_per_device)),
            bucket,
        };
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

    pub fn remove(&self, name: &str, generation: u64) {
        let mut online = self.online();
        if online
            .get(name)
            .is_some_and(|entry| entry.generation == generation)
        {
            online.remove(name);
        }
    }

    pub fn kick(&self, name: &str) {
        if let Some(entry) = self.online().remove(name) {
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
