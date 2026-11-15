//! How many sign-ins the `caudra connect` tunnel lets through, from one
//! network and from everyone, since anyone on the internet reaches it.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
pub(super) const PER_NETWORK: u32 = 10;
/// Also bounds how many networks one window remembers.
const OVERALL: u32 = 60;
/// An IPv6 host usually holds a whole /64, so it counts as one network.
const IPV6_NETWORK_BITS: u32 = 64;

/// Sign-in attempts in the current fixed window.
pub(crate) struct SignInLimits {
    window: Mutex<Window>,
}

struct Window {
    started: Instant,
    overall: u32,
    per_network: HashMap<IpAddr, u32>,
}

impl SignInLimits {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            window: Mutex::new(Window {
                started: now,
                overall: 0,
                per_network: HashMap::new(),
            }),
        }
    }

    /// Counts an attempt from `ip`, and says whether it is within both
    /// limits. A refused attempt counts toward neither.
    pub(crate) fn admit(&self, ip: IpAddr, now: Instant) -> bool {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if now.saturating_duration_since(window.started) >= WINDOW {
            window.started = now;
            window.overall = 0;
            window.per_network.clear();
        }
        if window.overall >= OVERALL {
            return false;
        }
        let attempts = window.per_network.entry(network(ip)).or_default();
        if *attempts >= PER_NETWORK {
            return false;
        }
        *attempts += 1;
        window.overall += 1;
        true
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
    use std::net::{Ipv4Addr, Ipv6Addr};

    use test_case::test_case;

    use super::*;

    const ONE_HOST: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, 1);
    const SAME_NETWORK: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0xffff, 0, 0, 9);
    const OTHER_NETWORK: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 3, 0, 0, 0, 1);

    fn admitted(limits: &SignInLimits, ip: IpAddr, now: Instant, attempts: u32) -> u32 {
        (0..attempts)
            .filter(|_| limits.admit(ip, now))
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
        assert_eq!(limits.admit(next.into(), now), admitted_next);
    }

    #[test]
    fn every_network_together_stays_within_the_overall_limit() {
        let now = Instant::now();
        let limits = SignInLimits::new(now);

        let total: u32 = (0..=OVERALL / PER_NETWORK)
            .map(|network| {
                let ip = Ipv4Addr::new(198, 51, 100, u8::try_from(network).unwrap());
                admitted(&limits, ip.into(), now, PER_NETWORK)
            })
            .sum();

        assert_eq!(total, OVERALL);
    }

    #[test]
    fn a_new_window_admits_again() {
        let now = Instant::now();
        let limits = SignInLimits::new(now);
        let ip = Ipv4Addr::new(198, 51, 100, 7).into();
        admitted(&limits, ip, now, PER_NETWORK);

        assert!(!limits.admit(ip, now));
        assert!(limits.admit(ip, now + WINDOW));
    }
}
