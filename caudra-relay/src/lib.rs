//! The caudra connect relay: an SNI router that splices browser TLS through device tunnels
//! untouched, the signed device API, a SQLite registry, and certificates through one ACME
//! account answering DNS-01 challenges itself.

mod acme;
mod api;
mod certificates;
mod cloudflare;
mod config;
mod issuer;
mod metrics;
mod names;
mod registry;
mod relay;
mod sni;
mod splice;
#[cfg(debug_assertions)]
pub mod testing;
#[cfg(test)]
mod tests;
mod throttle;
mod tls;
mod tunnels;

use std::time::{SystemTime, UNIX_EPOCH};

pub use acme::{AcmeAccount, AcmeIssuer, Challenges, LETS_ENCRYPT_DIRECTORY};
pub use cloudflare::CloudflareDns;
pub use config::{DEFAULT_DRAIN, DEFAULT_INACTIVE_AFTER, Limits, MAX_DRAIN, RelayConfig};
pub use issuer::{DeferredIssuer, DnsError, DnsProvider, IssueError, Issuer, TxtRecord};
pub use registry::{Registry, RegistryError};
pub use relay::{Relay, RelayError};

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
