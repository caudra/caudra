//! Per-address limits the relay checks before any signature, database or TLS work.

use std::{
    collections::HashMap,
    iter, mem,
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

#[cfg(debug_assertions)]
use tokio::sync::Notify;
use tokio::time::Instant;

/// Distinct keys one window of a [`RateLimit`] tracks, so a flood from many addresses cannot
/// grow the map.
const MAX_TRACKED_KEYS: usize = 64 * 1024;
/// Keys a full window has no room for share this one bucket.
const OVERFLOW_KEY: &str = "overflow";
/// The shared overflow bucket may use this many times what one address may.
const OVERFLOW_FACTOR: u32 = 16;
const IPV6_ADDRESS_SEGMENTS: usize = 4;
const IPV6_NETWORK_SEGMENTS: usize = 3;
const BITS_PER_SEGMENT: usize = 16;
/// One IPv6 /48 may use this many times what one of its /64s may, far below the 65,536 /64s
/// it holds.
pub const IPV6_NETWORK_FACTOR: u8 = 4;

/// Whom a per-address limit counts a client as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientKey {
    /// An IPv4 address, or an IPv6 /64, which one subscriber usually holds.
    pub address: String,
    /// The IPv6 /48 around `address`, which one site usually holds.
    pub network: Option<String>,
}

impl ClientKey {
    pub fn new(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(ip) => Self {
                address: ip.to_string(),
                network: None,
            },
            IpAddr::V6(ip) => Self {
                address: ipv6_prefix(ip, IPV6_ADDRESS_SEGMENTS),
                network: Some(ipv6_prefix(ip, IPV6_NETWORK_SEGMENTS)),
            },
        }
    }

    /// The IPv4 address, or the IPv6 /48 around the address, which network bans, the client
    /// network cap and the network a device registered from count as one network.
    pub fn site(&self) -> &str {
        self.network.as_deref().unwrap_or(&self.address)
    }

    /// Each key with the limit it counts against, when one address may use `limit`.
    pub fn limits(&self, limit: u32) -> impl Iterator<Item = (&str, u32)> {
        let network_limit = limit.saturating_mul(u32::from(IPV6_NETWORK_FACTOR));
        iter::once((self.address.as_str(), limit)).chain(
            self.network
                .as_deref()
                .map(|network| (network, network_limit)),
        )
    }
}

fn ipv6_prefix(ip: Ipv6Addr, segments: usize) -> String {
    let prefix: Vec<String> = ip.segments()[..segments]
        .iter()
        .map(|segment| format!("{segment:x}"))
        .collect();
    format!("{}::/{}", prefix.join(":"), segments * BITS_PER_SEGMENT)
}

/// At most `limit` requests per address in any `window`, estimated from the counts of the
/// current and the previous window, so turning a window over is one swap, never a scan.
pub struct RateLimit {
    limit: u32,
    window: Duration,
    windows: Mutex<Windows>,
}

struct Windows {
    started: Instant,
    current: HashMap<String, u32>,
    previous: HashMap<String, u32>,
}

impl Windows {
    /// The key `key` counts under: itself, or the shared overflow bucket once the window
    /// tracks as many keys as it may.
    fn bucket<'a>(&self, key: &'a str, limit: u32) -> (&'a str, u32) {
        match self.current.contains_key(key) || self.current.len() < MAX_TRACKED_KEYS {
            true => (key, limit),
            false => (OVERFLOW_KEY, limit.saturating_mul(OVERFLOW_FACTOR)),
        }
    }
}

impl RateLimit {
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            windows: Mutex::new(Windows {
                started: Instant::now(),
                current: HashMap::new(),
                previous: HashMap::new(),
            }),
        }
    }

    /// Counts a request from `client` and says whether it fits the limits of its address
    /// and, for IPv6, of its /48.
    pub fn allow(&self, client: &ClientKey) -> bool {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let mut elapsed = now.duration_since(windows.started);
        if elapsed >= self.window {
            let turned = mem::take(&mut windows.current);
            windows.previous = match elapsed >= 2 * self.window {
                true => HashMap::new(),
                false => turned,
            };
            windows.started = now;
            elapsed = Duration::ZERO;
        }
        let previous_weight = 1.0 - elapsed.as_secs_f64() / self.window.as_secs_f64();
        let mut keys = client
            .limits(self.limit)
            .map(|(key, limit)| windows.bucket(key, limit));
        let buckets = [keys.next(), keys.next()];
        let fits = buckets.iter().flatten().all(|&(key, limit)| {
            let previous = f64::from(windows.previous.get(key).copied().unwrap_or_default());
            let current = f64::from(windows.current.get(key).copied().unwrap_or_default());
            previous * previous_weight + current < f64::from(limit)
        });
        if fits {
            for (key, _) in buckets.into_iter().flatten() {
                *windows.current.entry(key.to_owned()).or_default() += 1;
            }
        }
        fits
    }

    /// Gives back a request [`RateLimit::allow`] counted for `client` in the current window.
    pub fn refund(&self, client: &ClientKey) {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        let keys: Vec<String> = client
            .limits(self.limit)
            .map(|(key, limit)| windows.bucket(key, limit).0.to_owned())
            .collect();
        for key in keys {
            if let Some(count) = windows.current.get_mut(&key) {
                *count = count.saturating_sub(1);
            }
        }
    }
}

/// Counts what each address, and each IPv6 /48, holds open at once, up to `limit` each.
pub struct Slots {
    limit: usize,
    held: Mutex<HashMap<String, usize>>,
    #[cfg(debug_assertions)]
    released: Notify,
}

/// One of a client's [`Slots`], given back when dropped.
pub struct Slot {
    slots: Arc<Slots>,
    client: ClientKey,
}

impl Slots {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            held: Mutex::default(),
            #[cfg(debug_assertions)]
            released: Notify::new(),
        })
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn limits(&self, client: &ClientKey) -> impl Iterator<Item = (String, usize)> {
        let network_limit = self.limit.saturating_mul(usize::from(IPV6_NETWORK_FACTOR));
        iter::once((client.address.clone(), self.limit)).chain(
            client
                .network
                .clone()
                .map(|network| (network, network_limit)),
        )
    }

    pub fn try_acquire(self: &Arc<Self>, client: &ClientKey) -> Option<Slot> {
        let mut held = self.held();
        let fits = self
            .limits(client)
            .all(|(key, limit)| held.get(&key).copied().unwrap_or_default() < limit);
        if !fits {
            return None;
        }
        for (key, _) in self.limits(client) {
            *held.entry(key).or_default() += 1;
        }
        drop(held);
        Some(Slot {
            slots: Arc::clone(self),
            client: client.clone(),
        })
    }

    /// Resolves once `client`'s address holds nothing.
    #[cfg(debug_assertions)]
    pub async fn released(&self, client: &ClientKey) {
        loop {
            let released = self.released.notified();
            if !self.held().contains_key(&client.address) {
                return;
            }
            released.await;
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = self.slots.held();
        for (key, _) in self.slots.limits(&self.client) {
            if let Some(count) = held.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    held.remove(&key);
                }
            }
        }
        drop(held);
        #[cfg(debug_assertions)]
        self.slots.released.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        time::Duration,
    };

    use test_case::test_case;
    use tokio::time::advance;

    use super::{
        ClientKey, IPV6_NETWORK_FACTOR, MAX_TRACKED_KEYS, OVERFLOW_FACTOR, RateLimit, Slots,
    };

    const CLIENT: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
    const OTHER: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
    const LIMIT: u32 = 2;
    const WINDOW: Duration = Duration::from_secs(60);
    const NETWORK: [u16; 3] = [0x2001, 0xdb8, 1];

    fn v4(ip: Ipv4Addr) -> ClientKey {
        ClientKey::new(IpAddr::V4(ip))
    }

    /// The `index`th /64 of one /48.
    fn subnet(index: u16) -> ClientKey {
        let [first, second, third] = NETWORK;
        ClientKey::new(IpAddr::V6(Ipv6Addr::new(
            first, second, third, index, 0, 0, 0, 1,
        )))
    }

    /// A /64 in another /48.
    fn other_site() -> ClientKey {
        let [first, second, third] = NETWORK;
        ClientKey::new(IpAddr::V6(Ipv6Addr::new(
            first,
            second,
            third + 1,
            0,
            0,
            0,
            0,
            1,
        )))
    }

    #[test_case(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)), "203.0.113.7", None ; "ipv4")]
    #[test_case(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 3, 4, 5, 6)), "2001:db8:1:2::/64", Some("2001:db8:1::/48") ; "ipv6_prefix")]
    #[test_case(IpAddr::V6(Ipv4Addr::new(198, 51, 100, 1).to_ipv6_mapped()), "198.51.100.1", None ; "ipv4_mapped")]
    fn client_key_groups_addresses(ip: IpAddr, address: &str, network: Option<&str>) {
        let key = ClientKey::new(ip);
        assert_eq!(
            (key.address.as_str(), key.network.as_deref()),
            (address, network)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limit_counts_each_address_and_recovers_over_two_windows() {
        let limit = RateLimit::new(LIMIT, WINDOW);
        let (client, other) = (v4(CLIENT), v4(OTHER));
        assert!(limit.allow(&client));
        assert!(limit.allow(&client));
        assert!(!limit.allow(&client));
        assert!(limit.allow(&other));
        advance(WINDOW).await;
        assert!(!limit.allow(&client));
        advance(WINDOW / 2).await;
        assert!(limit.allow(&client));
        advance(2 * WINDOW).await;
        assert!(limit.allow(&client));
        assert!(limit.allow(&client));
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limit_caps_an_ipv6_network_across_its_subnets() {
        let limit = RateLimit::new(LIMIT, WINDOW);
        let network_limit = LIMIT * u32::from(IPV6_NETWORK_FACTOR);
        let allowed = (0..)
            .take_while(|&index| limit.allow(&subnet(index)))
            .count();
        assert_eq!(allowed, usize::try_from(network_limit).unwrap());
        assert!(limit.allow(&other_site()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_window_counts_newcomers_in_one_shared_bucket() {
        let limit = RateLimit::new(1, WINDOW);
        for index in 0..MAX_TRACKED_KEYS {
            let octets = u32::try_from(index).unwrap().to_be_bytes();
            assert!(limit.allow(&v4(Ipv4Addr::from(octets))));
        }
        let newcomers = (0..)
            .map(|index: u32| v4(Ipv4Addr::from((u32::MAX - index).to_be_bytes())))
            .take_while(|newcomer| limit.allow(newcomer))
            .count();
        assert_eq!(newcomers, usize::try_from(OVERFLOW_FACTOR).unwrap());
    }

    #[test]
    fn slots_cap_each_address_until_released() {
        let slots = Slots::new(1);
        let (client, other) = (v4(CLIENT), v4(OTHER));
        let held = slots.try_acquire(&client).unwrap();
        assert!(slots.try_acquire(&client).is_none());
        let other = slots.try_acquire(&other);
        assert!(other.is_some());
        drop(held);
        assert!(slots.try_acquire(&client).is_some());
        drop(other);
        assert!(slots.held().is_empty());
    }

    #[test]
    fn slots_cap_an_ipv6_network_across_its_subnets() {
        let slots = Slots::new(1);
        let held: Vec<_> = (0..)
            .map_while(|index| slots.try_acquire(&subnet(index)))
            .collect();
        assert_eq!(held.len(), usize::from(IPV6_NETWORK_FACTOR));
        assert!(slots.try_acquire(&other_site()).is_some());
        drop(held);
        assert!(slots.try_acquire(&subnet(0)).is_some());
    }
}
