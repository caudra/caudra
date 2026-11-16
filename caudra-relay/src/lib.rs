//! The caudra connect relay: an SNI router that splices browser TLS through device tunnels
//! untouched, the signed device API, and a SQLite registry. The device authority, which binds
//! names to device keys and orders their certificates through one ACME account answering
//! DNS-01 challenges, runs in the relay or, split off, in `caudra-relay issuer` on a host of
//! its own that only the relay reaches.

mod acme;
mod api;
mod authority;
mod certificates;
mod config;
pub mod dns;
mod forward;
mod identity;
mod issuer;
mod issuer_server;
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

pub use acme::{AcmeAccount, AcmeIssuer, AcmeRevoker, Challenges, LETS_ENCRYPT_DIRECTORY, Solver};
pub use authority::{
    Authority, AuthorityConfig, CaRevocation, Revocation, RevokeError, Revoked, revoke,
};
pub use config::{DEFAULT_DRAIN, DEFAULT_INACTIVE_AFTER, Limits, MAX_DRAIN, RelayConfig};
pub use forward::{DeviceAuthority, RemoteIssuer, RemoteIssuerError};
pub use identity::{CertPin, Identity, IdentityError, PinError};
pub use issuer::{DeferredIssuer, DnsError, DnsProvider, IssueError, Issuer, Revoker, TxtRecord};
pub use issuer_server::{IssuerServer, IssuerStartError, RelayPins, RelaysError};
pub use registry::{Registry, RegistryError};
pub use relay::{OwnCertificate, Relay, RelayError};
pub use tls::AlpnChallenges;

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
