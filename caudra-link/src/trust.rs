use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use futures::future::{self, BoxFuture, FutureExt};
use serde::{Deserialize, Serialize};
use std::path::Path;
use url::Url;

use crate::{
    Invitation, LinkError, Result,
    identity::{Encoded, Locator, PublicIdentity, PublicKey, random_id},
};

/// v2 counts each change of which hub manages the node and names each hub's
/// tenure, and an older build, which would drop each pin's management as it
/// saved, refuses it.
pub const HUBS_VERSION: u32 = 2;
const PRE_ENROLLMENT_HUBS_VERSION: u32 = 1;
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

/// Which management of this node a hub was found to hold, so a change it
/// was let in for commits only while the same management holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    revision: u64,
    tenure: Locator,
    lapses_at: Option<u64>,
}

impl Enrollment {
    /// The node's management revision this enrollment was found under.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Names the hub's time managing this node. A new one starts each time
    /// a hub starts managing it, after a hand-over or a new pairing, and
    /// none ends while the hub keeps managing.
    pub fn tenure(&self) -> String {
        self.tenure.to_string()
    }

    /// When the hub's pin lapses, which ends its management with no write.
    pub fn lapses_at(&self) -> Option<u64> {
        self.lapses_at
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
    /// Moves each time a pin is added, removed, revoked, or changes whether
    /// its hub manages this node.
    #[serde(default)]
    management_revision: u64,
    /// The tenure of the hub whose pin manages this node, absent while no
    /// pin does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    management_tenure: Option<Locator>,
    hubs: Vec<HubPin>,
}

impl Registry {
    /// The pin of the hub that manages this node at `now_ms`: it names it
    /// the managing hub and still authorizes.
    fn managing_pin(&self, now_ms: u64) -> Option<&HubPin> {
        self.hubs
            .iter()
            .find(|pin| pin.management == Management::Managing && pin.authorize(now_ms).is_ok())
    }

    /// Whether the hub whose key has the fingerprint `hub` manages this node
    /// at `now_ms`.
    fn managing(&self, hub: &str, now_ms: u64) -> bool {
        self.managing_pin(now_ms)
            .is_some_and(|pin| pin.identity.fingerprint().to_string() == hub)
    }

    fn managing_id(&self) -> Option<&str> {
        self.hubs
            .iter()
            .find(|pin| pin.management == Management::Managing)
            .map(|pin| pin.id.as_str())
    }

    fn managed(&self) -> bool {
        self.managing_id().is_some()
    }

    fn enrollment(&self, pin: &HubPin) -> Option<Enrollment> {
        Some(Enrollment {
            revision: self.management_revision,
            tenure: self.management_tenure.clone()?,
            lapses_at: pin.expires_at,
        })
    }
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

    pub fn path(&self) -> &Path {
        self.file.path()
    }

    fn decode(data: Option<&[u8]>) -> Result<Registry> {
        let Some(data) = data else {
            return Ok(Registry {
                version: HUBS_VERSION,
                management_revision: 0,
                management_tenure: None,
                hubs: Vec::new(),
            });
        };
        let mut registry: Registry =
            serde_json::from_slice(data).map_err(|_| LinkError::CorruptStore(HUBS_FILE))?;
        match registry.version {
            HUBS_VERSION => {}
            PRE_ENROLLMENT_HUBS_VERSION => registry.version = HUBS_VERSION,
            version => {
                return Err(LinkError::StoreVersion {
                    file: HUBS_FILE,
                    version,
                });
            }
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
        if registry.management_tenure.is_none() && registry.managed() {
            registry.management_tenure = Some(Encoded(
                u128::from(registry.management_revision).to_be_bytes(),
            ));
        }
        Ok(registry)
    }

    pub fn list(&self) -> Result<Vec<HubPin>> {
        Ok(Self::decode(self.file.load()?.data.as_deref())?.hubs)
    }

    /// Saves `pin`, keeping the management of a pin saved before. A new pin
    /// enrolls as its own management asks, in the same write, except that
    /// one asking to manage while another hub manages stays operational.
    pub fn save(&self, pin: &HubPin) -> Result<()> {
        pin.identity.verify()?;
        self.update(|registry| {
            if let Some(old) = registry.hubs.iter_mut().find(|old| old.id == pin.id) {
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
                let management = match pin.management {
                    Management::Managing if registry.managed() => Management::Operational,
                    asked => asked,
                };
                registry.hubs.push(HubPin {
                    management,
                    ..pin.clone()
                });
                registry.management_revision += 1;
            }
            Ok(())
        })
    }

    /// Sets whether hub `id` manages this node, the only way a saved pin's
    /// [`Management`] changes. A hub made [`Management::Managing`] takes
    /// management from any other, which becomes operational. False when no
    /// hub has that id.
    pub fn set_management(&self, id: &str, management: Management) -> Result<bool> {
        self.update(|registry| {
            if !registry.hubs.iter().any(|pin| pin.id == id) {
                return Ok(false);
            }
            for pin in &mut registry.hubs {
                if pin.id == id {
                    pin.management = management;
                } else if management == Management::Managing
                    && pin.management == Management::Managing
                {
                    pin.management = Management::Operational;
                }
            }
            registry.management_revision += 1;
            Ok(true)
        })
    }

    /// The enrollment under which the hub whose key has the fingerprint
    /// `hub` manages this node at `now_ms`, `None` when it does not.
    pub fn enrollment(&self, hub: &str, now_ms: u64) -> Result<Option<Enrollment>> {
        Ok(self
            .managing_hub(now_ms)?
            .filter(|(managing, _)| managing == hub)
            .map(|(_, enrollment)| enrollment))
    }

    /// The fingerprint of the key of the hub that manages this node at
    /// `now_ms`, with its enrollment, `None` when no hub does.
    pub fn managing_hub(&self, now_ms: u64) -> Result<Option<(String, Enrollment)>> {
        let registry = Self::decode(self.file.load()?.data.as_deref())?;
        Ok(registry.managing_pin(now_ms).and_then(|pin| {
            Some((
                pin.identity.fingerprint().to_string(),
                registry.enrollment(pin)?,
            ))
        }))
    }

    /// Runs `commit` when hub `hub` still manages this node at `now_ms`
    /// under `enrollment`, and holds off every write of the pins until it
    /// returns, so no hand-over lands mid-commit. `None`, without running
    /// `commit`, once management changed or the pin lapsed. Fails `Busy`
    /// while a writer holds the pins.
    pub fn while_enrolled<T>(
        &self,
        hub: &str,
        enrollment: &Enrollment,
        now_ms: u64,
        commit: impl FnOnce() -> T,
    ) -> Result<Option<T>> {
        let _held = self.file.try_lease(false)?;
        let registry = Self::decode(self.file.load()?.data.as_deref())?;
        let current =
            registry.management_revision == enrollment.revision && registry.managing(hub, now_ms);
        Ok(current.then(commit))
    }

    /// Runs `commit` while no hub manages this node at `now_ms`, and holds
    /// off every write of the pins until it returns, so no hub starts
    /// managing mid-commit. `None`, without running `commit`, while one
    /// does. Fails `Busy` while a writer holds the pins.
    pub fn while_unmanaged<T>(&self, now_ms: u64, commit: impl FnOnce() -> T) -> Result<Option<T>> {
        let _held = self.file.try_lease(false)?;
        let registry = Self::decode(self.file.load()?.data.as_deref())?;
        Ok(registry.managing_pin(now_ms).is_none().then(commit))
    }

    /// Forgets hub `id`, revoked or not, so this node stops dialing it and
    /// may pair with it again. False when no hub has that id.
    pub fn remove(&self, id: &str) -> Result<bool> {
        self.update(|registry| {
            let before = registry.hubs.len();
            registry.hubs.retain(|pin| pin.id != id);
            let removed = registry.hubs.len() != before;
            registry.management_revision += u64::from(removed);
            Ok(removed)
        })
    }

    /// Applies `change` to the hubs as stored now, again on a fresh read
    /// whenever another writer saved first, so no writer loses another's pin.
    /// A hub that starts managing gets a new tenure.
    fn update<T>(&self, mut change: impl FnMut(&mut Registry) -> Result<T>) -> Result<T> {
        loop {
            let snapshot = self.file.load()?;
            let mut registry = Self::decode(snapshot.data.as_deref())?;
            let before = registry.managing_id().map(str::to_owned);
            let changed = change(&mut registry)?;
            match registry.managing_id() {
                None => registry.management_tenure = None,
                Some(after) if before.as_deref() != Some(after) => {
                    registry.management_tenure = Some(random_id()?);
                }
                Some(_) => {}
            }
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

    /// Notes every hub with the key `key` as revoked, and in the same write
    /// takes management from it.
    pub fn revoke(&self, key: &PublicKey, now_ms: u64) -> Result<()> {
        self.update(|registry| {
            for pin in registry
                .hubs
                .iter_mut()
                .filter(|pin| &pin.identity.ed25519_public == key)
            {
                pin.revoked_at = Some(now_ms);
                if pin.management == Management::Managing {
                    pin.management = Management::Operational;
                }
                registry.management_revision += 1;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use serde_json::{Value, json};
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::{AddressKind, HUBS_FILE, HUBS_VERSION, HubPin, HubTrust, Management, TrustState};
    use crate::{LinkError, NodeIdentity};

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const UNKNOWN: &str = "unknown";
    const ADDRESS: &str = "https://localhost/link";
    const DIRECTORY_MODE: u32 = 0o700;
    const NOW_MS: u64 = 1_000;
    const COMMITTED: &str = "committed";
    const PRE_ENROLLMENT_VERSION: u32 = 1;
    const NEWER_VERSION: u32 = HUBS_VERSION + 1;

    fn private_directory() -> TempDir {
        let mut builder = Builder::new();
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(DIRECTORY_MODE));
        builder.tempdir().unwrap()
    }

    fn pin(id: &str, management: Management) -> HubPin {
        HubPin {
            id: id.to_owned(),
            url: ADDRESS.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: id.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            management,
        }
    }

    fn trusting(ids: &[&str]) -> (TempDir, HubTrust) {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        for id in ids {
            trust.save(&pin(id, Management::Operational)).unwrap();
        }
        (directory, trust)
    }

    fn fingerprint(trust: &HubTrust, id: &str) -> String {
        let pins = trust.list().unwrap();
        let pin = pins.iter().find(|pin| pin.id == id).unwrap();
        pin.identity.fingerprint().to_string()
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

    #[test_case(&[], Management::Managing, Management::Managing ; "first_hub_asking_manages")]
    #[test_case(&[Management::Managing], Management::Managing, Management::Operational ; "another_manages_already")]
    #[test_case(&[Management::OptedOut], Management::Managing, Management::Managing ; "an_opted_out_hub_manages_nothing")]
    #[test_case(&[], Management::OptedOut, Management::OptedOut ; "asked_not_to_manage")]
    fn a_new_pin_enrolls_as_it_asks_unless_another_hub_manages(
        before: &[Management],
        asked: Management,
        expected: Management,
    ) {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        for management in before {
            trust.save(&pin(FIRST, *management)).unwrap();
        }

        trust.save(&pin(SECOND, asked)).unwrap();

        assert_eq!(managements(&trust).last(), Some(&expected));
    }

    #[test]
    fn revoking_a_hub_takes_its_management() {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        let managing = pin(FIRST, Management::Managing);
        trust.save(&managing).unwrap();

        trust
            .revoke(&managing.identity.ed25519_public, NOW_MS)
            .unwrap();

        let revoked = trust.list().unwrap().remove(0);
        assert_eq!(revoked.revoked_at, Some(NOW_MS));
        assert_eq!(revoked.management, Management::Operational);
        assert_eq!(
            trust
                .enrollment(&fingerprint(&trust, FIRST), NOW_MS)
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_pre_enrollment_file_upgrades_and_keeps_each_management() {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        let managing = pin(FIRST, Management::Managing);
        let opted_out = pin(SECOND, Management::OptedOut);
        let path = directory.path().join(HUBS_FILE);
        trust.remove(UNKNOWN).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "version": PRE_ENROLLMENT_VERSION,
                "hubs": [managing, opted_out],
            }))
            .unwrap(),
        )
        .unwrap();

        trust.set_management(UNKNOWN, Management::Managing).unwrap();

        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], HUBS_VERSION);
        assert_eq!(
            managements(&trust),
            [Management::Managing, Management::OptedOut]
        );
    }

    #[test]
    fn a_newer_file_is_refused() {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        trust.remove(UNKNOWN).unwrap();
        std::fs::write(
            directory.path().join(HUBS_FILE),
            serde_json::to_vec(&json!({ "version": NEWER_VERSION, "hubs": [] })).unwrap(),
        )
        .unwrap();

        assert!(matches!(
            trust.list(),
            Err(LinkError::StoreVersion {
                version: NEWER_VERSION,
                ..
            })
        ));
    }

    #[test]
    fn a_change_commits_while_its_hub_still_manages() {
        let (_directory, trust) = trusting(&[FIRST]);
        trust.set_management(FIRST, Management::Managing).unwrap();
        let hub = fingerprint(&trust, FIRST);
        let enrollment = trust.enrollment(&hub, NOW_MS).unwrap().unwrap();

        let committed = trust
            .while_enrolled(&hub, &enrollment, NOW_MS, || COMMITTED)
            .unwrap();

        assert_eq!(committed, Some(COMMITTED));
    }

    #[test_case(Management::Managing, true ; "managed")]
    #[test_case(Management::OptedOut, false ; "opted_out")]
    #[test_case(Management::Operational, false ; "operational")]
    fn the_managing_hub_is_the_one_whose_pin_manages(management: Management, managed: bool) {
        let (_directory, trust) = trusting(&[FIRST, SECOND]);
        trust.set_management(FIRST, management).unwrap();

        let managing = trust.managing_hub(NOW_MS).unwrap();

        assert_eq!(
            managing,
            managed.then(|| {
                let hub = fingerprint(&trust, FIRST);
                let enrollment = trust.enrollment(&hub, NOW_MS).unwrap().unwrap();
                (hub, enrollment)
            })
        );
    }

    #[test_case(Management::Operational ; "handed_away")]
    #[test_case(Management::Managing ; "handed_away_and_back")]
    fn a_change_never_commits_once_management_moved(last: Management) {
        let (_directory, trust) = trusting(&[FIRST, SECOND]);
        trust.set_management(FIRST, Management::Managing).unwrap();
        let hub = fingerprint(&trust, FIRST);
        let enrollment = trust.enrollment(&hub, NOW_MS).unwrap().unwrap();
        trust.set_management(SECOND, Management::Managing).unwrap();
        if last == Management::Managing {
            trust.set_management(FIRST, Management::Managing).unwrap();
        }

        let committed = trust
            .while_enrolled(&hub, &enrollment, NOW_MS, || COMMITTED)
            .unwrap();

        assert_eq!(committed, None);
    }

    #[test]
    fn an_expired_pin_neither_enrolls_nor_commits() {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        trust
            .save(&HubPin {
                expires_at: Some(NOW_MS),
                ..pin(FIRST, Management::Managing)
            })
            .unwrap();
        let hub = fingerprint(&trust, FIRST);
        let before = NOW_MS - 1;
        let enrollment = trust.enrollment(&hub, before).unwrap().unwrap();

        assert_eq!(trust.enrollment(&hub, NOW_MS).unwrap(), None);
        assert_eq!(enrollment.lapses_at(), Some(NOW_MS));
        assert_eq!(
            trust
                .while_enrolled(&hub, &enrollment, NOW_MS, || COMMITTED)
                .unwrap(),
            None
        );
    }

    fn tenure(trust: &HubTrust) -> Option<String> {
        trust
            .managing_hub(NOW_MS)
            .unwrap()
            .map(|(_, enrollment)| enrollment.tenure())
    }

    #[test]
    fn pairing_another_hub_keeps_the_tenure() {
        let (_directory, trust) = trusting(&[FIRST]);
        trust.set_management(FIRST, Management::Managing).unwrap();
        let before = tenure(&trust);

        trust.save(&pin(SECOND, Management::Operational)).unwrap();
        trust.set_management(FIRST, Management::Managing).unwrap();

        assert!(before.is_some());
        assert_eq!(tenure(&trust), before);
    }

    #[test]
    fn pairing_the_same_key_again_starts_a_new_tenure() {
        let directory = private_directory();
        let trust = HubTrust::open(directory.path()).unwrap();
        let managing = pin(FIRST, Management::Managing);
        trust.save(&managing).unwrap();
        let before = tenure(&trust).unwrap();

        trust.remove(FIRST).unwrap();
        assert_eq!(tenure(&trust), None);
        trust.save(&managing).unwrap();

        assert_ne!(tenure(&trust).unwrap(), before);
    }

    #[test]
    fn handing_management_away_and_back_starts_a_new_tenure() {
        let (_directory, trust) = trusting(&[FIRST, SECOND]);
        trust.set_management(FIRST, Management::Managing).unwrap();
        let before = tenure(&trust).unwrap();

        trust.set_management(SECOND, Management::Managing).unwrap();
        let handed = tenure(&trust).unwrap();
        trust.set_management(FIRST, Management::Managing).unwrap();

        assert_ne!(handed, before);
        assert_ne!(tenure(&trust).unwrap(), before);
        assert_ne!(tenure(&trust).unwrap(), handed);
    }

    #[test_case(Management::Managing, false ; "managed")]
    #[test_case(Management::OptedOut, true ; "opted_out")]
    fn a_change_of_the_nodes_own_commits_only_while_no_hub_manages(
        management: Management,
        commits: bool,
    ) {
        let (_directory, trust) = trusting(&[FIRST]);
        trust.set_management(FIRST, management).unwrap();

        let committed = trust.while_unmanaged(NOW_MS, || COMMITTED).unwrap();

        assert_eq!(committed.is_some(), commits);
    }

    #[test]
    fn no_hub_starts_managing_while_a_change_of_the_nodes_own_commits() {
        let (_directory, trust) = trusting(&[FIRST]);

        let handed = trust
            .while_unmanaged(NOW_MS, || trust.set_management(FIRST, Management::Managing))
            .unwrap()
            .unwrap();

        assert!(matches!(handed, Err(LinkError::Storage(_))), "{handed:?}");
        assert_eq!(managements(&trust), [Management::Operational]);
    }
}
