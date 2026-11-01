use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::{
    LinkError, Result,
    identity::{PublicIdentity, PublicKey},
};

pub const HUBS_VERSION: u32 = 1;
const REGISTRY_LIMIT: usize = 1024 * 1024;
const HUBS_FILE: &str = "link/hubs.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    Pending,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubPin {
    pub id: String,
    pub url: String,
    pub label: String,
    #[serde(flatten)]
    pub identity: PublicIdentity,
    pub state: TrustState,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<u64>,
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

pub struct HubTrust {
    file: PrivateFile,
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
        let registry: Registry =
            serde_json::from_slice(data).map_err(|_| LinkError::CorruptStore(HUBS_FILE))?;
        if registry.version != HUBS_VERSION {
            return Err(LinkError::StoreVersion {
                file: HUBS_FILE,
                version: registry.version,
            });
        }
        for hub in &registry.hubs {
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
        loop {
            let snapshot = self.file.load()?;
            let mut registry = Self::decode(snapshot.data.as_deref())?;
            if let Some(old) = registry.hubs.iter_mut().find(|old| old.id == pin.id) {
                if old.identity != pin.identity {
                    return Err(LinkError::Authentication);
                }
                if old.revoked_at.is_some() && pin.revoked_at.is_none() {
                    return Err(LinkError::Closed(crate::CloseCode::Revoked));
                }
                *old = pin.clone();
            } else {
                registry.hubs.push(pin.clone());
            }
            match self
                .file
                .compare_exchange(&snapshot.revision, Some(&serde_json::to_vec(&registry)?))
            {
                Ok(_) => return Ok(()),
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
