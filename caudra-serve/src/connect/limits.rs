//! Failed sign-ins through the connect tunnel, limited per network.

use lru::LruCache;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
pub(super) const PER_NETWORK: u32 = 10;
const MAX_NETWORKS: usize = 4096;
/// An IPv6 host usually holds a whole /64, so it counts as one network.
const IPV6_NETWORK_BITS: u32 = 64;

/// Sign-in attempts in the current fixed window.
pub(crate) struct SignInLimits {
    window: Mutex<Window>,
}

struct Window {
    started: Instant,
    per_network: LruCache<IpAddr, u32>,
}

impl SignInLimits {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            window: Mutex::new(Window {
                started: now,
                per_network: LruCache::unbounded(),
            }),
        }
    }

    pub(crate) fn admit(&self, ip: IpAddr, now: Instant) -> Option<Instant> {
        self.with_window(now, |window| {
            let network = network(ip);
            if let Some(attempts) = window.per_network.get_mut(&network) {
                if *attempts >= PER_NETWORK {
                    return None;
                }
                *attempts += 1;
            } else {
                if window.per_network.len() == MAX_NETWORKS {
                    window.per_network.pop_lru();
                }
                window.per_network.put(network, 1);
            }
            Some(window.started)
        })
    }

    pub(crate) fn succeeded(&self, ip: IpAddr, started: Instant) {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if window.started == started
            && let Some(attempts) = window.per_network.get_mut(&network(ip))
        {
            *attempts = attempts.saturating_sub(1);
        }
    }

    fn with_window<T>(&self, now: Instant, apply: impl FnOnce(&mut Window) -> T) -> T {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if now.saturating_duration_since(window.started) >= WINDOW {
            window.started = now;
            window.per_network.clear();
        }
        apply(&mut window)
    }
}

fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => {
            let mask = u128::MAX << (u128::BITS - IPV6_NETWORK_BITS);
            IpAddr::V6((ip.to_bits() & mask).into())
        }
        ip => ip,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::Barrier;
    use std::thread;
    use std::time::Instant;

    use test_case::test_case;

    use super::{MAX_NETWORKS, PER_NETWORK, SignInLimits, WINDOW};

    const ONE_HOST: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, 1);
    const SAME_NETWORK: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0xffff, 0, 0, 9);
    const OTHER_NETWORK: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 3, 0, 0, 0, 1);
    const SUCCESSFUL_ATTEMPTS: u32 = 100;
    const CONCURRENT_ATTEMPTS: usize = PER_NETWORK as usize * 2;

    fn admitted(limits: &SignInLimits, ip: IpAddr, now: Instant, attempts: u32) -> u32 {
        (0..attempts)
            .filter(|_| limits.admit(ip, now).is_some())
            .count()
            .try_into()
            .unwrap()
    }

    #[test_case(SAME_NETWORK, false ; "same_ipv6_network")]
    #[test_case(OTHER_NETWORK, true ; "other_ipv6_network")]
    fn one_network_gets_its_own_share(next: Ipv6Addr, admitted_next: bool) {
        let now = Instant::now();
        let limits = SignInLimits::new(now);

        assert_eq!(
            admitted(&limits, ONE_HOST.into(), now, PER_NETWORK + 1),
            PER_NETWORK
        );
        assert_eq!(limits.admit(next.into(), now).is_some(), admitted_next);
    }

    #[test_case(60 ; "former_global_limit")]
    #[test_case(5000 ; "bounded_network_cache")]
    fn failed_attempts_never_block_other_networks(networks: u32) {
        let now = Instant::now();
        let limits = SignInLimits::new(now);

        let total: u32 = (0..networks)
            .map(|network| {
                let ip = Ipv4Addr::from(network);
                admitted(&limits, ip.into(), now, PER_NETWORK)
            })
            .sum();

        assert_eq!(total, networks * PER_NETWORK);
        assert!(limits.window.lock().unwrap().per_network.len() <= MAX_NETWORKS);
    }

    #[test]
    fn successful_attempts_leave_the_budget_unchanged() {
        let now = Instant::now();
        let limits = SignInLimits::new(now);
        for _ in 0..SUCCESSFUL_ATTEMPTS {
            let reserved = limits.admit(ONE_HOST.into(), now).unwrap();
            limits.succeeded(ONE_HOST.into(), reserved);
        }
        assert_eq!(
            admitted(&limits, ONE_HOST.into(), now, PER_NETWORK + 1),
            PER_NETWORK
        );
    }

    #[test]
    fn a_new_window_admits_again() {
        let now = Instant::now();
        let limits = SignInLimits::new(now);
        let ip = Ipv4Addr::new(198, 51, 100, 7).into();
        admitted(&limits, ip, now, PER_NETWORK);

        assert!(limits.admit(ip, now).is_none());
        assert!(limits.admit(ip, now + WINDOW).is_some());
    }

    #[test]
    fn concurrent_attempts_reserve_the_budget_before_redeeming() {
        let now = Instant::now();
        let limits = SignInLimits::new(now);
        let barrier = Barrier::new(CONCURRENT_ATTEMPTS);
        let admitted = thread::scope(|scope| {
            let attempts: Vec<_> = (0..CONCURRENT_ATTEMPTS)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        limits.admit(ONE_HOST.into(), now).is_some()
                    })
                })
                .collect();
            attempts
                .into_iter()
                .map(|attempt| u32::from(attempt.join().unwrap()))
                .sum::<u32>()
        });
        assert_eq!(admitted, PER_NETWORK);
        assert!(limits.admit(ONE_HOST.into(), now).is_none());
    }

    #[test]
    fn a_late_success_does_not_refund_the_next_window() {
        let now = Instant::now();
        let limits = SignInLimits::new(now);
        let reserved = limits.admit(ONE_HOST.into(), now).unwrap();
        let next = now + WINDOW;
        assert_eq!(
            admitted(&limits, ONE_HOST.into(), next, PER_NETWORK),
            PER_NETWORK
        );
        limits.succeeded(ONE_HOST.into(), reserved);
        assert!(limits.admit(ONE_HOST.into(), next).is_none());
    }
}
