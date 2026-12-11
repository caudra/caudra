//! What the hub works on for its nodes' hub provider accounts, bounded: the lease
//! requests and quota readings each link, and every link together, may
//! have in flight, and one vault lend shared by every request that asks
//! the same of a provider account at once, so one refresh serves them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use caudra_providers::provider_accounts::hub::Lease;

/// How many lease requests the hub works on for one link at once.
const MAX_LEASES_PER_LINK: usize = 8;
/// How many lease requests the hub works on for every link together.
const MAX_LEASES: usize = 64;
/// How many quota readings the hub notes for one link at once.
const MAX_READINGS_PER_LINK: usize = 4;
/// How many quota readings the hub notes for every link together.
const MAX_READINGS: usize = 32;

/// One request a bound let in, given back when it drops.
pub(super) struct InFlight(Vec<Arc<AtomicUsize>>);

impl InFlight {
    /// Takes one place under each `(count, bound)`, or none once any count
    /// is at its bound.
    fn take(bounds: [(&Arc<AtomicUsize>, usize); 2]) -> Option<Self> {
        let mut taken = Self(Vec::with_capacity(bounds.len()));
        for (count, bound) in bounds {
            if count.fetch_add(1, Ordering::SeqCst) >= bound {
                count.fetch_sub(1, Ordering::SeqCst);
                return None;
            }
            taken.0.push(Arc::clone(count));
        }
        Some(taken)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        for count in &self.0 {
            count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// One link's lease requests and quota readings in flight.
#[derive(Default)]
pub(super) struct LinkWork {
    leases: Arc<AtomicUsize>,
    readings: Arc<AtomicUsize>,
}

/// What a vault lend came to, which every request that shared it gets.
#[derive(Clone)]
pub(super) enum Lent {
    Lease(Lease),
    SignedOut,
    Failed,
}

/// The provider, the provider account, and the token the node saw refused.
type LendKey = (String, String, Option<String>);

#[derive(Default)]
struct Flight {
    lent: Mutex<Option<Lent>>,
    done: Condvar,
}

/// Ends a flight, failed unless its lend finished, however its leader
/// stops, so no request waits on it for good.
struct Landing<'a> {
    work: &'a LeaseWork,
    key: LendKey,
    flight: Arc<Flight>,
}

impl Drop for Landing<'_> {
    fn drop(&mut self) {
        locked(&self.flight.lent).get_or_insert(Lent::Failed);
        locked(&self.work.flights).remove(&self.key);
        self.flight.done.notify_all();
    }
}

/// The hub's lease work across every link.
#[derive(Default)]
pub(super) struct LeaseWork {
    leases: Arc<AtomicUsize>,
    readings: Arc<AtomicUsize>,
    flights: Mutex<HashMap<LendKey, Arc<Flight>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LeaseWork {
    /// A place for one more lease request over `link`, `None` while the
    /// link or the hub has as many in flight as it takes.
    pub(super) fn lease(&self, link: &LinkWork) -> Option<InFlight> {
        InFlight::take([
            (&link.leases, MAX_LEASES_PER_LINK),
            (&self.leases, MAX_LEASES),
        ])
    }

    /// A place for one more quota reading over `link`, `None` while the
    /// link or the hub has as many in flight as it takes.
    pub(super) fn reading(&self, link: &LinkWork) -> Option<InFlight> {
        InFlight::take([
            (&link.readings, MAX_READINGS_PER_LINK),
            (&self.readings, MAX_READINGS),
        ])
    }

    /// What `lend` came to for `provider`'s `provider_account` and the token
    /// `rejected`: run here, or, while a lend of the same is running,
    /// that one's answer. Blocks, so async code calls it off the runtime's
    /// workers.
    pub(super) fn lend(
        &self,
        provider: &str,
        provider_account: &str,
        rejected: Option<&str>,
        lend: impl FnOnce() -> Lent,
    ) -> Lent {
        let key = (
            provider.to_owned(),
            provider_account.to_owned(),
            rejected.map(str::to_owned),
        );
        let (flight, leading) = {
            let mut flights = locked(&self.flights);
            match flights.get(&key) {
                Some(flight) => (Arc::clone(flight), false),
                None => {
                    let flight = Arc::<Flight>::default();
                    flights.insert(key.clone(), Arc::clone(&flight));
                    (flight, true)
                }
            }
        };
        if leading {
            let landing = Landing {
                work: self,
                key,
                flight: Arc::clone(&flight),
            };
            let lent = lend();
            *locked(&flight.lent) = Some(lent.clone());
            drop(landing);
            return lent;
        }
        let mut lent = locked(&flight.lent);
        loop {
            if let Some(lent) = lent.as_ref() {
                return lent.clone();
            }
            lent = flight
                .done
                .wait(lent)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    use caudra_providers::provider_accounts::hub::Lease;

    use super::{LeaseWork, Lent, LinkWork, MAX_LEASES, MAX_LEASES_PER_LINK};

    const PROVIDER: &str = "openrouter";
    const PROVIDER_ACCOUNT: &str = "work";
    const KEY: &str = "sk-canary-key";
    const ASKING: usize = 4;
    /// The flight's holders besides its waiters: the map, the leader, and
    /// the landing that ends it, and this test.
    const LEADER_HOLDS: usize = 4;

    #[test]
    fn a_link_takes_a_bounded_number_of_lease_requests() {
        let work = LeaseWork::default();
        let link = LinkWork::default();
        let held: Vec<_> = (0..MAX_LEASES_PER_LINK)
            .map(|_| work.lease(&link).unwrap())
            .collect();

        assert!(work.lease(&link).is_none());
        assert!(work.lease(&LinkWork::default()).is_some());
        drop(held);
        assert!(work.lease(&link).is_some());
    }

    #[test]
    fn every_link_together_takes_a_bounded_number_of_lease_requests() {
        let work = LeaseWork::default();
        let links: Vec<LinkWork> = (0..MAX_LEASES).map(|_| LinkWork::default()).collect();
        let _held: Vec<_> = links.iter().map(|link| work.lease(link).unwrap()).collect();

        assert!(work.lease(&LinkWork::default()).is_none());
    }

    /// Requests that ask the same of a provider account while its lend runs wait
    /// for that lend's answer instead of running their own.
    #[test]
    fn concurrent_lends_of_one_provider_account_run_once() {
        let work = LeaseWork::default();
        let (ran, release) = (AtomicUsize::new(0), Barrier::new(2));
        let lend = || {
            ran.fetch_add(1, Ordering::SeqCst);
            Lent::Lease(Lease::ApiKey {
                key: KEY.to_owned(),
                host: None,
            })
        };

        let answers: Vec<Lent> = thread::scope(|scope| {
            let leader = scope.spawn(|| {
                work.lend(PROVIDER, PROVIDER_ACCOUNT, None, || {
                    release.wait();
                    lend()
                })
            });
            let flight = loop {
                if let Some(flight) = work.flights.lock().unwrap().values().next() {
                    break Arc::clone(flight);
                }
                thread::yield_now();
            };
            let followers: Vec<_> = (0..ASKING)
                .map(|_| scope.spawn(|| work.lend(PROVIDER, PROVIDER_ACCOUNT, None, lend)))
                .collect();
            while Arc::strong_count(&flight) < LEADER_HOLDS + ASKING {
                thread::yield_now();
            }
            release.wait();
            followers
                .into_iter()
                .chain([leader])
                .map(|asked| asked.join().unwrap())
                .collect()
        });

        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert!(answers.iter().all(|lent| matches!(lent, Lent::Lease(_))));
    }
}
