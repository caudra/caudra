//! The relay's daily cap on the client networks that reach each device. A network is an IPv4
//! address or an IPv6 /48, which the relay records only as a keyed hash, and it counts while it
//! was active in the last day. The network that brings a device to the review threshold raises a
//! flag in the database, which the relay reports to its authority until acknowledged, and is
//! still admitted. A client from a network beyond the cap gets a TLS `access_denied` alert
//! instead of the device, and the relay reports the device to its authority once per window.
//!
//! Each device's admitted networks and how long it stays capped are kept in memory, so most
//! connections, and every connection to a capped device, are decided without the database.

use std::{
    collections::HashMap,
    fmt::Write,
    mem,
    net::IpAddr,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use tracing::warn;

use crate::{
    registry::{
        CLIENT_NETWORK_REFRESH_SECS, CappedDevice, DAY_SECS, NetworkAdmission, Pruned, Registry,
        RegistryError,
    },
    secret::Secret,
    throttle::ClientKey,
};

/// A plaintext TLS record holding a fatal `access_denied` alert: content type 21, version 1.2,
/// two bytes of level 2 and description 49.
pub(crate) const ACCESS_DENIED_ALERT: [u8; 7] = [0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x31];
/// Devices whose networks are kept in memory. Past this, a device that is not capped makes
/// room, and a new device is decided by the database alone while every kept one is capped.
const MAX_DEVICES: usize = 64 * 1024;
/// How often a failing database is logged at most.
const ERROR_LOG_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct DeviceNetworks {
    /// When each admitted network was last active as the database holds it, by its hash.
    seen: HashMap<String, u64>,
    /// Until when no new network gets a slot; zero when the device is not capped.
    capped_until: u64,
}

impl DeviceNetworks {
    fn capped(&self, now: u64) -> bool {
        self.capped_until > now
    }

    fn forget_inactive(&mut self, now: u64) {
        let since = now.saturating_sub(DAY_SECS);
        self.seen.retain(|_, last_seen| *last_seen > since);
    }
}

/// What memory alone says of a client network.
enum Known {
    /// Admitted, and its activity is fresh enough as stored.
    Admitted,
    /// Admitted, and its activity is due to be written again.
    Stale,
    /// The device is capped, and this network is not one of its own.
    Capped,
    Unknown,
}

pub(crate) struct NetworkCap {
    secret: Secret,
    /// The relay's device zone, whose authority hears of the flags this cap raises.
    device_zone: String,
    review_at: u32,
    cap: u32,
    devices: Mutex<HashMap<String, DeviceNetworks>>,
    /// Devices capped since the last sync told the authority.
    unreported: Mutex<Vec<CappedDevice>>,
    reviews: AtomicU64,
    refusals: AtomicU64,
    errors: AtomicU64,
    error_logged: Mutex<Option<Instant>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl NetworkCap {
    pub fn new(secret: Secret, device_zone: String, review_at: u32, cap: u32) -> Self {
        Self {
            secret,
            device_zone,
            review_at,
            cap,
            devices: Mutex::default(),
            unreported: Mutex::default(),
            reviews: AtomicU64::new(0),
            refusals: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            error_logged: Mutex::default(),
        }
    }

    /// The keyed hash of the network around `ip`, in hexadecimal: its IPv4 address, or its
    /// IPv6 /48, so one site cannot fill a device's cap from the /64s it holds.
    fn mac(&self, ip: IpAddr) -> String {
        let tag = self.secret.sign(ClientKey::new(ip).site().as_bytes());
        tag.as_ref().iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
    }

    fn known(&self, device: &str, mac: &str, now: u64) -> Known {
        let devices = locked(&self.devices);
        let Some(networks) = devices.get(device) else {
            return Known::Unknown;
        };
        match networks.seen.get(mac) {
            Some(&last_seen) if last_seen > now.saturating_sub(DAY_SECS) => {
                match now.saturating_sub(last_seen) < CLIENT_NETWORK_REFRESH_SECS {
                    true => Known::Admitted,
                    false => Known::Stale,
                }
            }
            _ if networks.capped(now) => Known::Capped,
            _ => Known::Unknown,
        }
    }

    /// Whether `device` takes a client from `ip` at `now`: from a network active for it in the
    /// last day, or from a new one while it counts fewer than the cap. A database failure
    /// refuses a network the device has not admitted, and admits one it has.
    pub async fn admit(&self, registry: &Registry, device: &str, ip: IpAddr, now: u64) -> bool {
        let mac = self.mac(ip);
        match self.known(device, &mac, now) {
            Known::Admitted => return true,
            Known::Capped => {
                self.refusals.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            Known::Stale => {
                match registry
                    .refresh_client_network(device.to_owned(), mac.clone(), now)
                    .await
                {
                    Ok(()) => self.remember(device, mac, now, now),
                    Err(error) => self.failed(device, &error),
                }
                return true;
            }
            Known::Unknown => {}
        }
        let admission = registry
            .admit_client_network(
                self.device_zone.clone(),
                device.to_owned(),
                mac.clone(),
                self.review_at,
                self.cap,
                now,
            )
            .await;
        match admission {
            Ok(NetworkAdmission::Admitted { last_seen }) => {
                self.remember(device, mac, last_seen, now);
                true
            }
            Ok(NetworkAdmission::Added { flagged }) => {
                self.remember(device, mac, now, now);
                if flagged {
                    self.flagged(device);
                }
                true
            }
            Ok(NetworkAdmission::Capped { until, counted }) => {
                self.refused(device, until, counted, now);
                false
            }
            Err(error) => {
                self.failed(device, &error);
                false
            }
        }
    }

    /// Keeps an admitted network in memory, making room among the devices when needed.
    fn remember(&self, device: &str, mac: String, last_seen: u64, now: u64) {
        let mut devices = locked(&self.devices);
        if !devices.contains_key(device) && !make_room(&mut devices, now) {
            return;
        }
        let networks = devices.entry(device.to_owned()).or_default();
        networks.forget_inactive(now);
        networks.seen.insert(mac, last_seen);
    }

    /// Counts a refusal, keeps the device capped in memory until `until` with the networks it
    /// counts, and logs and queues the first refusal of its window for the authority.
    fn refused(&self, device: &str, until: u64, counted: Vec<(String, u64)>, now: u64) {
        self.refusals.fetch_add(1, Ordering::Relaxed);
        let mut devices = locked(&self.devices);
        let new_window = devices
            .get(device)
            .is_none_or(|networks| !networks.capped(now));
        if devices.contains_key(device) || make_room(&mut devices, now) {
            let networks = devices.entry(device.to_owned()).or_default();
            networks.capped_until = until;
            networks.seen.extend(counted);
            networks.forget_inactive(now);
        }
        drop(devices);
        if !new_window {
            return;
        }
        warn!(
            device,
            cap = self.cap,
            capped_until = until,
            "the device reached its daily cap of client networks, refusing new ones"
        );
        locked(&self.unreported).push(CappedDevice {
            id: device.to_owned(),
            until,
        });
    }

    /// Counts and logs a device whose new network raised a review flag.
    fn flagged(&self, device: &str) {
        self.reviews.fetch_add(1, Ordering::Relaxed);
        warn!(
            device,
            review_at = self.review_at,
            cap = self.cap,
            "the device reached the review threshold of daily client networks, still admitting them"
        );
    }

    fn failed(&self, device: &str, error: &RegistryError) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        let mut logged = locked(&self.error_logged);
        if logged.is_some_and(|logged| logged.elapsed() < ERROR_LOG_INTERVAL) {
            return;
        }
        *logged = Some(Instant::now());
        warn!(
            device,
            %error,
            errors = self.errors.load(Ordering::Relaxed),
            "the client network cap could not reach its database, refusing networks it has not admitted"
        );
    }

    /// Counts a database failure while reading or acknowledging the flags a sync reports.
    pub fn flag_report_failed(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    /// The devices capped since the last call, for the next sync to report.
    pub fn take_unreported(&self) -> Vec<CappedDevice> {
        mem::take(&mut *locked(&self.unreported))
    }

    /// Queues devices again that a failed sync did not report.
    pub fn unreported_again(&self, capped: Vec<CappedDevice>) {
        locked(&self.unreported).extend(capped);
    }

    /// Forgets what left the window at `now`, in memory and in `registry`.
    pub async fn prune(&self, registry: &Registry, now: u64) -> Result<Pruned, RegistryError> {
        forget_idle(&mut locked(&self.devices), now);
        registry.prune_client_networks(now).await
    }

    pub fn reviews(&self) -> u64 {
        self.reviews.load(Ordering::Relaxed)
    }

    pub fn refusals(&self) -> u64 {
        self.refusals.load(Ordering::Relaxed)
    }

    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

/// Forgets the devices with no active network that are not capped.
fn forget_idle(devices: &mut HashMap<String, DeviceNetworks>, now: u64) {
    devices.retain(|_, networks| {
        networks.forget_inactive(now);
        networks.capped(now) || !networks.seen.is_empty()
    });
}

/// Whether `devices` has room for one more: after forgetting idle devices, by dropping one
/// that is not capped, which the database still answers for. A capped device is never dropped
/// before its cap ends.
fn make_room(devices: &mut HashMap<String, DeviceNetworks>, now: u64) -> bool {
    if devices.len() < MAX_DEVICES {
        return true;
    }
    forget_idle(devices, now);
    if devices.len() < MAX_DEVICES {
        return true;
    }
    let evicted = devices
        .iter()
        .find(|(_, networks)| !networks.capped(now))
        .map(|(device, _)| device.clone());
    evicted.is_some_and(|device| devices.remove(&device).is_some())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs,
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
    };

    use rusqlite::Connection;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{DeviceNetworks, MAX_DEVICES, NetworkCap, make_room};
    use crate::{
        registry::{DAY_SECS, FlaggedDevice, HOUR_SECS, Registry},
        secret::Secret,
    };

    const DB_FILE: &str = "relay.db";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const DEVICE: &str = "device-id";
    const OTHER_DEVICE: &str = "other-device-id";
    const CAP: u32 = 2;
    const REVIEW_AT: u32 = 2;
    const ABOVE_REVIEW: u32 = 3;
    const NOW: u64 = 1_700_000_000;
    const MAC_HEX_CHARS: usize = 64;
    const MAPPED: Ipv6Addr = Ipv4Addr::new(203, 0, 113, 1).to_ipv6_mapped();

    fn v4(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
    }

    fn v6(site: u16, subnet: u16) -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, site, subnet, 0, 0, 0, 1))
    }

    fn open(directory: &TempDir) -> Registry {
        Registry::open(&directory.path().join(DB_FILE)).unwrap()
    }

    fn with_secret(secret: Secret, review_at: u32, cap: u32) -> NetworkCap {
        NetworkCap::new(secret, DEVICE_ZONE.into(), review_at, cap)
    }

    fn cap(limit: u32) -> NetworkCap {
        with_secret(Secret::random().unwrap(), limit, limit)
    }

    #[tokio::test]
    async fn new_networks_are_admitted_up_to_the_cap_and_seen_ones_always() {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = cap(CAP);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        assert!(cap.admit(&registry, DEVICE, v4(2), NOW).await);
        assert!(!cap.admit(&registry, DEVICE, v4(3), NOW).await);
        assert!(!cap.admit(&registry, DEVICE, v4(4), NOW).await);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW + HOUR_SECS).await);
        assert!(cap.admit(&registry, OTHER_DEVICE, v4(3), NOW).await);
        assert_eq!(cap.refusals(), 2);
        assert_eq!(cap.take_unreported().len(), 1);
        assert!(cap.take_unreported().is_empty());
    }

    #[tokio::test]
    async fn reaching_the_review_threshold_flags_a_device_once_per_crossing_and_admits_it() {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = with_secret(Secret::random().unwrap(), REVIEW_AT, ABOVE_REVIEW);
        let flag = |at| FlaggedDevice {
            id: DEVICE.into(),
            networks: REVIEW_AT,
            at,
        };
        let first = NOW + HOUR_SECS;

        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        assert!(
            registry
                .pending_client_network_flags(DEVICE_ZONE.into())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(cap.admit(&registry, DEVICE, v4(2), first).await);
        let pending = registry
            .pending_client_network_flags(DEVICE_ZONE.into())
            .await
            .unwrap();
        assert_eq!(pending, vec![flag(first)]);
        registry
            .client_network_flags_reported(DEVICE_ZONE.into(), pending)
            .await
            .unwrap();
        assert!(
            registry
                .pending_client_network_flags(DEVICE_ZONE.into())
                .await
                .unwrap()
                .is_empty()
        );

        let back_to_review = NOW + DAY_SECS;
        assert!(cap.admit(&registry, DEVICE, v4(3), back_to_review).await);
        assert!(cap.admit(&registry, DEVICE, v4(4), back_to_review).await);
        assert!(!cap.admit(&registry, DEVICE, v4(5), back_to_review).await);
        assert!(
            registry
                .pending_client_network_flags(DEVICE_ZONE.into())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!((cap.reviews(), cap.refusals()), (1, 1));

        let next_day = back_to_review + DAY_SECS;
        assert!(cap.admit(&registry, DEVICE, v4(6), next_day).await);
        assert!(cap.admit(&registry, DEVICE, v4(7), next_day).await);
        assert_eq!(
            registry
                .pending_client_network_flags(DEVICE_ZONE.into())
                .await
                .unwrap(),
            vec![flag(next_day)]
        );
        assert_eq!(cap.reviews(), 2);
    }

    #[tokio::test]
    async fn a_slot_frees_only_once_its_network_was_idle_for_a_day() {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = cap(CAP);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        assert!(cap.admit(&registry, DEVICE, v4(2), NOW + HOUR_SECS).await);
        assert!(
            !cap.admit(&registry, DEVICE, v4(3), NOW + DAY_SECS - 1)
                .await
        );
        assert_eq!(cap.take_unreported()[0].until, NOW + DAY_SECS);
        assert!(cap.admit(&registry, DEVICE, v4(3), NOW + DAY_SECS).await);
        assert!(!cap.admit(&registry, DEVICE, v4(4), NOW + DAY_SECS).await);
        assert_eq!(cap.take_unreported()[0].until, NOW + HOUR_SECS + DAY_SECS);
    }

    #[test_case(true ; "in_memory")]
    #[test_case(false ; "after_a_restart")]
    #[tokio::test]
    async fn a_network_active_again_before_its_day_ends_keeps_its_slot(remembered: bool) {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let secret = Secret::random().unwrap();
        let first = with_secret(secret.clone(), CAP, CAP);
        assert!(first.admit(&registry, DEVICE, v4(1), NOW).await);
        assert!(first.admit(&registry, DEVICE, v4(2), NOW + HOUR_SECS).await);
        let returning = NOW + DAY_SECS - 1;
        assert!(first.admit(&registry, DEVICE, v4(1), returning).await);
        let fresh = with_secret(secret, CAP, CAP);
        let cap = match remembered {
            true => &first,
            false => &fresh,
        };

        assert!(!cap.admit(&registry, DEVICE, v4(3), NOW + DAY_SECS).await);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW + DAY_SECS).await);
        assert_eq!(cap.take_unreported()[0].until, NOW + HOUR_SECS + DAY_SECS);
    }

    #[test_case(v6(1, 1), v6(1, 2), true ; "same_slash_48")]
    #[test_case(v6(1, 1), v6(2, 1), false ; "another_slash_48")]
    #[test_case(v4(1), IpAddr::V6(MAPPED), true ; "mapped_ipv4")]
    #[test_case(v4(1), v4(2), false ; "another_ipv4_address")]
    #[tokio::test]
    async fn a_network_is_an_ipv4_address_or_an_ipv6_slash_48(
        first: IpAddr,
        second: IpAddr,
        same: bool,
    ) {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = cap(1);
        assert!(cap.admit(&registry, DEVICE, first, NOW).await);
        assert_eq!(cap.admit(&registry, DEVICE, second, NOW).await, same);
    }

    #[tokio::test]
    async fn admitted_networks_survive_a_restart_and_store_no_address() {
        let directory = TempDir::new().unwrap();
        let secret = Secret::random().unwrap();
        let address = v4(1);
        {
            let registry = open(&directory);
            let cap = with_secret(secret.clone(), 1, 1);
            assert!(cap.admit(&registry, DEVICE, address, NOW).await);
        }
        let registry = open(&directory);
        let cap = with_secret(secret, 1, 1);
        assert!(cap.admit(&registry, DEVICE, address, NOW + HOUR_SECS).await);
        assert!(!cap.admit(&registry, DEVICE, v4(2), NOW + HOUR_SECS).await);
        drop(registry);
        let text = address.to_string();
        for entry in fs::read_dir(directory.path()).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(
                !bytes
                    .windows(text.len())
                    .any(|window| window == text.as_bytes())
            );
        }
        let macs: Vec<String> = Connection::open(directory.path().join(DB_FILE))
            .unwrap()
            .prepare("SELECT network_mac FROM client_networks")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(macs.len(), 1);
        assert_eq!(macs[0].len(), MAC_HEX_CHARS);
    }

    #[tokio::test]
    async fn pruning_forgets_networks_idle_for_a_day() {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = cap(1);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        assert_eq!(
            cap.prune(&registry, NOW + HOUR_SECS)
                .await
                .unwrap()
                .networks,
            0
        );
        assert_eq!(
            cap.prune(&registry, NOW + DAY_SECS).await.unwrap().networks,
            1
        );
        assert!(cap.admit(&registry, DEVICE, v4(2), NOW + DAY_SECS).await);
    }

    #[tokio::test]
    async fn a_failing_database_refuses_new_networks_and_keeps_admitted_ones() {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = cap(CAP);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        Connection::open(directory.path().join(DB_FILE))
            .unwrap()
            .execute_batch("DROP TABLE client_networks")
            .unwrap();

        assert!(!cap.admit(&registry, DEVICE, v4(2), NOW).await);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        assert!(
            cap.admit(&registry, DEVICE, v4(1), NOW + 2 * HOUR_SECS)
                .await
        );
        assert_eq!(cap.errors(), 2);
        assert_eq!(cap.refusals(), 0);
    }

    #[tokio::test]
    async fn a_capped_device_is_decided_without_the_database() {
        let directory = TempDir::new().unwrap();
        let registry = open(&directory);
        let cap = cap(1);
        assert!(cap.admit(&registry, DEVICE, v4(1), NOW).await);
        assert!(!cap.admit(&registry, DEVICE, v4(2), NOW).await);
        Connection::open(directory.path().join(DB_FILE))
            .unwrap()
            .execute_batch("DROP TABLE client_networks")
            .unwrap();

        assert!(!cap.admit(&registry, DEVICE, v4(3), NOW + HOUR_SECS).await);
        assert!(
            cap.admit(&registry, DEVICE, v4(1), NOW + HOUR_SECS - 1)
                .await
        );
        assert_eq!((cap.refusals(), cap.errors()), (2, 0));
    }

    fn capped_until(until: u64) -> DeviceNetworks {
        DeviceNetworks {
            capped_until: until,
            ..DeviceNetworks::default()
        }
    }

    #[test]
    fn making_room_never_drops_a_capped_device() {
        let mut devices: HashMap<String, DeviceNetworks> = (0..MAX_DEVICES)
            .map(|index| (index.to_string(), capped_until(NOW + 1)))
            .collect();
        assert!(!make_room(&mut devices, NOW));
        assert_eq!(devices.len(), MAX_DEVICES);
        devices.remove("0");
        devices.insert(
            DEVICE.into(),
            DeviceNetworks {
                seen: HashMap::from([(DEVICE.to_owned(), NOW)]),
                capped_until: 0,
            },
        );
        assert!(make_room(&mut devices, NOW));
        assert!(!devices.contains_key(DEVICE));
        assert!(devices.values().all(|networks| networks.capped(NOW)));
        devices.insert(OTHER_DEVICE.into(), capped_until(NOW + 1));
        assert!(make_room(&mut devices, NOW + 1));
        assert!(devices.is_empty());
    }
}
