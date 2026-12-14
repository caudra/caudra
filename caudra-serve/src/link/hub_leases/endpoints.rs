//! Tells the sessions of this process when the decision and embedding
//! endpoints the hub lends, or their keys, change, so each takes the active
//! one as it reads now without a restart.

use std::collections::BTreeMap;

use caudra_agent::decisions::follow::notify_endpoints_changed;
use caudra_link::control::{HubEndpoint, ModelClass};
use caudra_providers::provider_accounts::hub::Lease;
use sha2::{Digest, Sha256};
use tracing::info;

use super::{HubLeases, Key};

/// What decides the endpoints the node takes from its hub: the definitions
/// it lends in the tenure it manages the node in now, and each endpoint
/// key held, as a digest, never the key.
#[derive(PartialEq, Eq)]
struct Seen {
    lent: Vec<String>,
    keys: BTreeMap<Key, (Option<String>, Option<[u8; 32]>)>,
}

/// Tells every session the endpoints moved once it drops, if what the node
/// takes changed since it was made. Made before a change takes the lock,
/// it drops after the change let go of it, as a session that hears of it
/// reads the endpoints again under that lock.
pub(super) struct EndpointsNotice<'a> {
    leases: &'a HubLeases,
    before: Seen,
}

impl Drop for EndpointsNotice<'_> {
    fn drop(&mut self) {
        if self.leases.endpoints_seen() != self.before {
            info!("the model endpoints the hub lends changed");
            notify_endpoints_changed();
        }
    }
}

impl HubLeases {
    pub(super) fn endpoints_notice(&self) -> EndpointsNotice<'_> {
        EndpointsNotice {
            leases: self,
            before: self.endpoints_seen(),
        }
    }

    fn endpoints_seen(&self) -> Seen {
        let lender = self.leasing().lent.as_ref().map(|lent| lent.hub.clone());
        let tenure = lender.and_then(|hub| self.tenure(&hub));
        let leasing = self.leasing();
        let lent = leasing
            .lent
            .as_ref()
            .filter(|lent| tenure.as_ref() == Some(&lent.tenure))
            .map(|lent| lent.told.iter().map(HubEndpoint::digest).collect())
            .unwrap_or_default();
        let keys = leasing
            .held
            .iter()
            .filter(|((_, provider, _), _)| ModelClass::of(provider).is_some())
            .map(|(key, held)| {
                let digest = match &held.lease {
                    Lease::ApiKey { key, .. } => Some(Sha256::digest(key.as_bytes()).into()),
                    Lease::Access(_) => None,
                };
                (key.clone(), (held.definition.clone(), digest))
            })
            .collect();
        Seen { lent, keys }
    }
}
