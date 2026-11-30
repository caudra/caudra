use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use futures::future::{self, BoxFuture, FutureExt};
use serde::{Deserialize, Serialize};
use std::path::Path;
use url::Url;

use crate::{
    Invitation, LinkError, Result,
    identity::{PublicIdentity, PublicKey},
};

pub const HUBS_VERSION: u32 = 1;
const REGISTRY_LIMIT: usize = 1024 * 1024;
const HUBS_FILE: &str = "link/hubs.json";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressKind {
    #[default]
    Direct,
    Tailnet,
    Connect,
}

impl AddressKind {
    pub fn is_direct(&self) -> bool {
        *self == Self::Direct
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubAddress {
    pub url: String,
    pub kind: AddressKind,
}

impl HubAddress {
    pub fn new(url: Url, kind: AddressKind) -> Result<Self> {
        let url = Invitation::address(url)?;
        if kind == AddressKind::Connect && url.scheme() != "wss" {
            return Err(LinkError::Invitation);
        }
        Ok(Self {
            url: url.into(),
            kind,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    Pending,
    Active,
}

/// Whether a paired hub manages this node: changes its settings and
/// accounts for it. At most one hub manages a node; the others only reach
/// its workloads.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Management {
    Managing,
    #[default]
    Operational,
    /// Paired with `--no-manage`, or management was stopped here: the hub
    /// manages it only once the node's owner hands it management.
    OptedOut,
}

impl Management {
    pub fn is_operational(&self) -> bool {
        *self == Self::Operational
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubPin {
    pub id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "AddressKind::is_direct")]
    pub url_kind: AddressKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<HubAddress>,
    pub label: String,
    #[serde(flatten)]
    pub identity: PublicIdentity,
    pub state: TrustState,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Management::is_operational")]
    pub management: Management,
}

impl HubPin {
    pub fn authorize(&self, now_ms: u64) -> Result<&PublicIdentity> {
        if self.revoked_at.is_some() || self.expires_at.is_some_and(|expiry| expiry <= now_ms) {
            return Err(LinkError::Closed(crate::CloseCode::Revoked));
        }
        self.identity.verify()?;
        Ok(&self.identity)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    hubs: Vec<HubPin>,
}

/// The pins a node's handshakes read and save. [`HubTrust`] reaches its
/// file on the caller's thread; a store on an async runtime can reach it
/// off the runtime's workers instead.
pub trait HubPins: Send + Sync {
    fn load_pin<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<HubPin>>>;
    fn save_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<()>>;
}

pub struct HubTrust {
    file: PrivateFile,
}

impl HubPins for HubTrust {
    fn load_pin<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<HubPin>>> {
        future::ready(
            self.list()
                .map(|pins| pins.into_iter().find(|pin| pin.id == id)),
        )
        .boxed()
    }

    fn save_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<()>> {
        future::ready(self.save(pin)).boxed()
    }
}

impl HubTrust {
    pub fn open(state_dir: &Path) -> Result<Self> {
        Ok(Self {
            file: PrivateFile::new(state_dir.join(HUBS_FILE), REGISTRY_LIMIT)?,
        })
    }

    fn decode(data: Option<&[u8]>) -> Result<Registry> {
        let Some(data) = data else {
            return Ok(Registry {
                version: HUBS_VERSION,
                hubs: Vec::new(),
            });
        };
        let mut registry: Registry =
            serde_json::from_slice(data).map_err(|_| LinkError::CorruptStore(HUBS_FILE))?;
        if registry.version != HUBS_VERSION {
            return Err(LinkError::StoreVersion {
                file: HUBS_FILE,
                version: registry.version,
            });
        }
        for hub in &mut registry.hubs {
            if hub.addresses.is_empty() {
                hub.addresses.push(HubAddress {
                    url: hub.url.clone(),
                    kind: hub.url_kind.clone(),
                });
            }
            hub.identity
                .verify()
                .map_err(|_| LinkError::CorruptStore(HUBS_FILE))?;
        }
        Ok(registry)
    }

    pub fn list(&self) -> Result<Vec<HubPin>> {
        Ok(Self::decode(self.file.load()?.data.as_deref())?.hubs)
    }

    pub fn save(&self, pin: &HubPin) -> Result<()> {
        pin.identity.verify()?;
        self.update(|hubs| {
            if let Some(old) = hubs.iter_mut().find(|old| old.id == pin.id) {
                if old.identity != pin.identity {
                    return Err(LinkError::Authentication);
                }
                if old.revoked_at.is_some() && pin.revoked_at.is_none() {
                    return Err(LinkError::Closed(crate::CloseCode::Revoked));
                }
                *old = HubPin {
                    management: old.management,
                    ..pin.clone()
                };
            } else {
                hubs.push(HubPin {
                    management: Management::Operational,
                    ..pin.clone()
                });
            }
            Ok(())
        })
    }

    /// Sets whether hub `id` manages this node, the only way a pin's
    /// [`Management`] changes. A hub made [`Management::Managing`] takes
    /// management from any other, which becomes operational. False when no
    /// hub has that id.
    pub fn set_management(&self, id: &str, management: Management) -> Result<bool> {
        self.update(|hubs| {
            if !hubs.iter().any(|pin| pin.id == id) {
                return Ok(false);
            }
            for pin in hubs.iter_mut() {
                if pin.id == id {
                    pin.management = management;
                } else if management == Management::Managing
                    && pin.management == Management::Managing
                {
                    pin.management = Management::Operational;
                }
            }
            Ok(true)
        })
    }

    /// Forgets hub `id`, revoked or not, so this node stops dialing it and
    /// may pair with it again. False when no hub has that id.
    pub fn remove(&self, id: &str) -> Result<bool> {
        self.update(|hubs| {
            let before = hubs.len();
            hubs.retain(|pin| pin.id != id);
            Ok(hubs.len() != before)
        })
    }

    /// Applies `change` to the hubs as stored now, again on a fresh read
    /// whenever another writer saved first, so no writer loses another's pin.
    fn update<T>(&self, mut change: impl FnMut(&mut Vec<HubPin>) -> Result<T>) -> Result<T> {
        loop {
            let snapshot = self.file.load()?;
            let mut registry = Self::decode(snapshot.data.as_deref())?;
            let changed = change(&mut registry.hubs)?;
            match self
                .file
                .compare_exchange(&snapshot.revision, Some(&serde_json::to_vec(&registry)?))
            {
                Ok(_) => return Ok(changed),
                Err(PrivateFileError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn revoke(&self, key: &PublicKey, now_ms: u64) -> Result<()> {
        for mut pin in self
            .list()?
            .into_iter()
            .filter(|pin| &pin.identity.ed25519_public == key)
        {
            pin.revoked_at = Some(now_ms);
            self.save(&pin)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::{AddressKind, HubPin, HubTrust, Management, TrustState};
    use crate::NodeIdentity;

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const UNKNOWN: &str = "unknown";
    const ADDRESS: &str = "https://localhost/link";
    const DIRECTORY_MODE: u32 = 0o700;

    fn trusting(ids: &[&str]) -> (TempDir, HubTrust) {
        let mut builder = Builder::new();
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(DIRECTORY_MODE));
        let directory = builder.tempdir().unwrap();
        let trust = HubTrust::open(directory.path()).unwrap();
        for id in ids {
            trust
                .save(&HubPin {
                    id: (*id).to_owned(),
                    url: ADDRESS.to_owned(),
                    url_kind: AddressKind::Direct,
                    addresses: Vec::new(),
                    label: (*id).to_owned(),
                    identity: NodeIdentity::generate().unwrap().public().clone(),
                    state: TrustState::Active,
                    created_at: 0,
                    expires_at: None,
                    revoked_at: None,
                    management: Management::Managing,
                })
                .unwrap();
        }
        (directory, trust)
    }

    fn managements(trust: &HubTrust) -> Vec<Management> {
        trust
            .list()
            .unwrap()
            .iter()
            .map(|pin| pin.management)
            .collect()
    }

    #[test]
    fn a_saved_pin_never_sets_its_own_management() {
        let (_directory, trust) = trusting(&[FIRST]);
        trust.set_management(FIRST, Management::OptedOut).unwrap();
        let pin = trust.list().unwrap().remove(0);

        trust
            .save(&HubPin {
                management: Management::Managing,
                ..pin
            })
            .unwrap();

        assert_eq!(managements(&trust), [Management::OptedOut]);
    }

    #[test_case(SECOND, Management::Managing, &[Management::Operational, Management::Managing] ; "managing_takes_it_from_the_other")]
    #[test_case(FIRST, Management::OptedOut, &[Management::OptedOut, Management::Operational] ; "opting_out_leaves_the_others")]
    fn at_most_one_hub_manages(id: &str, management: Management, expected: &[Management]) {
        let (_directory, trust) = trusting(&[FIRST, SECOND]);
        trust.set_management(FIRST, Management::Managing).unwrap();

        assert!(trust.set_management(id, management).unwrap());

        assert_eq!(managements(&trust), expected);
    }

    #[test]
    fn an_unknown_hub_changes_nothing() {
        let (_directory, trust) = trusting(&[FIRST]);

        assert!(!trust.set_management(UNKNOWN, Management::Managing).unwrap());
        assert_eq!(managements(&trust), [Management::Operational]);
    }
}
