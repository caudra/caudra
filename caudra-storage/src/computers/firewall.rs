use std::fmt;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::ComputerStore;
use super::lifecycle::{COMPUTER, LifecycleError, Reference, required};
use super::templates::computers_where;
use crate::id::{ComputerId, HubFirewallProfileId, IdParseError};
use crate::sessions::{SessionError, from_i64, to_i64};

const FIREWALL: &str = "firewall";
const PROFILE: &str = "firewall profile";
const PROFILE_COLUMNS: &str =
    "profile_id, name, policy, revision, updated_ms, source, hub, tenure, hub_profile_id, digest";
const REVISION_FIELD: &str = "computer_lifecycles.firewall_revision";
const APPLIED_FIELD: &str = "computer_lifecycles.firewall_applied";
const APPLIED_BOOT_FIELD: &str = "computer_lifecycles.firewall_applied_boot";
const PROFILE_REVISION_FIELD: &str = "computer_firewall_profiles.revision";
const PROFILE_UPDATED_FIELD: &str = "computer_firewall_profiles.updated_ms";
const PROFILE_SOURCE_FIELD: &str = "computer_firewall_profiles.source";
const HUB_PROFILE_FIELD: &str = "computer_firewall_profiles.hub_profile_id";
const LOCAL: &str = "local";
const HUB: &str = "hub";
const DETACHED: &str = "detached";
const HUB_SUFFIX: &str = " (hub)";
const FIRST_REVISION: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FirewallProfileId(i64);

impl FirewallProfileId {
    pub fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for FirewallProfileId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallSource {
    Own(String),
    Profile {
        id: FirewallProfileId,
        revision: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub profile: Option<FirewallProfileId>,
    pub policy: String,
    pub mirror_policy: Option<String>,
    pub revision: u64,
    pub applied_revision: u64,
    pub applied_boot: Option<u64>,
}

impl Firewall {
    pub fn effective_policy(&self) -> &str {
        self.mirror_policy.as_deref().unwrap_or(&self.policy)
    }

    pub fn enforced(&self, boot: u64) -> bool {
        self.applied_boot == Some(boot) && self.applied_revision == self.revision
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallProfile {
    pub id: FirewallProfileId,
    pub name: String,
    pub policy: String,
    pub revision: u64,
    pub updated_ms: u64,
    pub source: ProfileSource,
    /// The digest of the hub's policy a hub's copy holds.
    pub digest: Option<String>,
}

/// Where a firewall profile comes from: this machine, the hub that manages it in `tenure`, or a
/// hub that no longer assigns it, whose rules it keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProfileSource {
    Local,
    Hub {
        hub: String,
        tenure: String,
        profile: HubFirewallProfileId,
    },
    Detached {
        hub: String,
        profile: HubFirewallProfileId,
    },
}

/// A firewall profile the managing hub assigns this machine: its id, its name, its policy and
/// that policy's digest. `adopt` names the local profile at the revision it was imported from,
/// whose policy has the same digest, which becomes the copy in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubMirror {
    pub profile: HubFirewallProfileId,
    pub name: String,
    pub policy: String,
    pub digest: String,
    pub adopt: Option<(FirewallProfileId, u64)>,
}

/// What a sync made of one hub profile's copy. A changed copy still holds its old policy, which
/// the caller replaces with [`ComputerStore::update_mirror`] once it holds the followers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirrorPlan {
    Current(FirewallProfile),
    Created(FirewallProfile),
    Adopted(FirewallProfile),
    Changed(FirewallProfile),
}

impl MirrorPlan {
    pub fn profile(&self) -> &FirewallProfile {
        match self {
            Self::Current(profile)
            | Self::Created(profile)
            | Self::Adopted(profile)
            | Self::Changed(profile) => profile,
        }
    }
}

/// What a sync did: each copy, in the order asked, and the copies it detached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorSync {
    pub plans: Vec<MirrorPlan>,
    pub detached: Vec<FirewallProfile>,
}

/// How a computer's firewall or a profile stands, which moves with each change a page shows,
/// a hub copy detaching or renamed without new rules among them.
#[derive(Debug, PartialEq, Eq)]
pub struct FirewallRevision {
    id: String,
    revision: i64,
    applied: Option<i64>,
    boot: Option<i64>,
    name: Option<String>,
    source: Option<String>,
    hub: Option<String>,
}

impl ComputerStore {
    pub fn firewall_revisions(&self) -> Result<Vec<FirewallRevision>, LifecycleError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT computer_id, firewall_revision, firewall_applied, firewall_applied_boot, \
                 NULL, NULL, NULL \
             FROM computer_lifecycles WHERE firewall_revision > 0 \
             UNION ALL SELECT CAST(profile_id AS TEXT), revision, NULL, NULL, name, source, hub \
             FROM computer_firewall_profiles ORDER BY 1",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(FirewallRevision {
                id: row.get(0)?,
                revision: row.get(1)?,
                applied: row.get(2)?,
                boot: row.get(3)?,
                name: row.get(4)?,
                source: row.get(5)?,
                hub: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn firewall(&self, computer: ComputerId) -> Result<Option<Firewall>, LifecycleError> {
        firewall_in(self.database.connection(), computer)
    }

    pub fn set_firewall(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        source: &FirewallSource,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        required(&transaction, computer)?;
        let (profile, policy) = match source {
            FirewallSource::Own(policy) => (None, Some(policy.as_str())),
            FirewallSource::Profile { id, revision } => {
                let profile = profile_in(&transaction, *id)?
                    .ok_or_else(|| LifecycleError::missing(PROFILE, id))?;
                if profile.revision != *revision {
                    return Err(LifecycleError::Changed(PROFILE));
                }
                (Some(id.get()), None)
            }
        };
        let revision = expected_revision
            .checked_add(1)
            .ok_or(LifecycleError::Changed(FIREWALL))?;
        let changed = transaction.execute(
            "UPDATE computer_lifecycles SET firewall_profile = ?3, firewall_policy = ?4, \
                 firewall_revision = ?5, mirror_policy = NULL \
             WHERE computer_id = ?1 AND firewall_revision = ?2",
            params![
                computer.to_string(),
                to_i64(expected_revision, REVISION_FIELD)?,
                profile,
                policy,
                to_i64(revision, REVISION_FIELD)?,
            ],
        )?;
        if changed == 0 {
            return Err(LifecycleError::Changed(FIREWALL));
        }
        transaction.commit()?;
        Ok(revision)
    }

    pub fn set_package_mirrors(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        policy: Option<&str>,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        let revision = expected_revision
            .checked_add(1)
            .ok_or(LifecycleError::Changed(FIREWALL))?;
        let changed = transaction.execute(
            "UPDATE computer_lifecycles SET mirror_policy = ?3, firewall_revision = ?4 \
             WHERE computer_id = ?1 AND firewall_revision = ?2 AND firewall_revision > 0 \
             AND (mirror_policy IS NULL) = (?3 IS NOT NULL)",
            params![
                computer.to_string(),
                to_i64(expected_revision, REVISION_FIELD)?,
                policy,
                to_i64(revision, REVISION_FIELD)?
            ],
        )?;
        if changed != 1 {
            return Err(LifecycleError::Changed(FIREWALL));
        }
        transaction.commit()?;
        Ok(revision)
    }

    pub fn confirm_firewall(
        &mut self,
        computer: ComputerId,
        boot: u64,
        revision: u64,
    ) -> Result<bool, LifecycleError> {
        let transaction = self.immediate()?;
        if required(&transaction, computer)?.boot != boot {
            return Err(LifecycleError::Changed(COMPUTER));
        }
        let saved = firewall_in(&transaction, computer)?
            .filter(|saved| revision >= FIRST_REVISION && revision <= saved.revision)
            .ok_or(LifecycleError::Changed(FIREWALL))?;
        let applied = match saved.applied_boot == Some(boot) {
            true => saved.applied_revision.max(revision),
            false => revision,
        };
        transaction.execute(
            "UPDATE computer_lifecycles SET firewall_applied = ?2, firewall_applied_boot = ?3 \
             WHERE computer_id = ?1",
            params![
                computer.to_string(),
                to_i64(applied, APPLIED_FIELD)?,
                to_i64(boot, APPLIED_BOOT_FIELD)?,
            ],
        )?;
        transaction.commit()?;
        Ok(applied == saved.revision)
    }

    pub fn create_profile(
        &mut self,
        name: &str,
        policy: &str,
        now_ms: u64,
    ) -> Result<FirewallProfile, LifecycleError> {
        let transaction = self.immediate()?;
        if transaction
            .prepare_cached("SELECT 1 FROM computer_firewall_profiles WHERE name = ?1")?
            .exists([name])?
        {
            return Err(LifecycleError::NameTaken {
                what: PROFILE,
                name: name.to_owned(),
            });
        }
        transaction.execute(
            "INSERT INTO computer_firewall_profiles (name, policy, revision, updated_ms) \
             VALUES (?1, ?2, ?3, ?4)",
            params![
                name,
                policy,
                to_i64(FIRST_REVISION, PROFILE_REVISION_FIELD)?,
                to_i64(now_ms, PROFILE_UPDATED_FIELD)?,
            ],
        )?;
        let profile = FirewallProfile {
            id: FirewallProfileId(transaction.last_insert_rowid()),
            name: name.to_owned(),
            policy: policy.to_owned(),
            revision: FIRST_REVISION,
            updated_ms: now_ms,
            source: ProfileSource::Local,
            digest: None,
        };
        transaction.commit()?;
        Ok(profile)
    }

    pub fn profile(
        &self,
        profile: FirewallProfileId,
    ) -> Result<Option<FirewallProfile>, LifecycleError> {
        profile_in(self.database.connection(), profile)
    }

    pub fn profiles(&self) -> Result<Vec<FirewallProfile>, LifecycleError> {
        profiles_in(self.database.connection())
    }

    pub fn update_profile(
        &mut self,
        profile: FirewallProfileId,
        expected_revision: u64,
        reviewed: &[ComputerId],
        policy: &str,
        now_ms: u64,
    ) -> Result<(), LifecycleError> {
        let transaction = self.immediate()?;
        if let Some(found) = profile_in(&transaction, profile)? {
            local_only(&found, true)?;
        }
        replace_policy(
            &transaction,
            profile,
            expected_revision,
            reviewed,
            policy,
            now_ms,
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Replaces the policy of the hub's copy `profile` with `policy` of `digest`, as
    /// [`Self::update_profile`] does a local one's.
    pub fn update_mirror(
        &mut self,
        profile: FirewallProfileId,
        expected_revision: u64,
        reviewed: &[ComputerId],
        policy: &str,
        digest: &str,
        now_ms: u64,
    ) -> Result<(), LifecycleError> {
        let transaction = self.immediate()?;
        let found = profile_in(&transaction, profile)?
            .ok_or_else(|| LifecycleError::missing(PROFILE, profile))?;
        if !matches!(found.source, ProfileSource::Hub { .. }) {
            return Err(LifecycleError::Changed(PROFILE));
        }
        replace_policy(
            &transaction,
            profile,
            expected_revision,
            reviewed,
            policy,
            now_ms,
        )?;
        transaction.execute(
            "UPDATE computer_firewall_profiles SET digest = ?2 WHERE profile_id = ?1",
            params![profile.get(), digest],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Brings the copies of hub `hub`, managing this machine in `tenure`, to `desired`, in one
    /// transaction. Each copy takes its name, a free one, and the hub's tenure. A copy whose
    /// digest differs is [`MirrorPlan::Changed`]. Every other copy of `hub` detaches, but those
    /// `kept` names, which keep what they hold. Copies of other hubs stay as they are.
    pub fn sync_mirrors(
        &mut self,
        hub: &str,
        tenure: &str,
        desired: &[HubMirror],
        kept: &[HubFirewallProfileId],
        now_ms: u64,
    ) -> Result<MirrorSync, LifecycleError> {
        let transaction = self.immediate()?;
        let held: Vec<HubFirewallProfileId> = desired
            .iter()
            .map(|mirror| mirror.profile)
            .chain(kept.iter().copied())
            .collect();
        let detached = detach_in(&transaction, |source| match source {
            ProfileSource::Hub {
                hub: from,
                tenure: during,
                profile,
            } => *from == hub && (*during != tenure || !held.contains(profile)),
            _ => false,
        })?;
        let mut plans = Vec::new();
        for mirror in desired {
            plans.push(mirror_in(&transaction, hub, tenure, mirror, now_ms)?);
        }
        transaction.commit()?;
        Ok(MirrorSync { plans, detached })
    }

    /// Detaches every copy of a hub but those of a hub and tenure `kept` names, as a change of
    /// which hub manages this machine does.
    pub fn detach_mirrors(
        &mut self,
        kept: &[(&str, &str)],
    ) -> Result<Vec<FirewallProfile>, LifecycleError> {
        let transaction = self.immediate()?;
        let detached = detach_in(&transaction, |source| match source {
            ProfileSource::Hub { hub, tenure, .. } => {
                !kept.contains(&(hub.as_str(), tenure.as_str()))
            }
            _ => false,
        })?;
        transaction.commit()?;
        Ok(detached)
    }

    /// Makes detached profile `profile`, at `expected_revision`, a local one. A local profile
    /// stays as it is, and a copy the hub still manages is refused.
    pub fn keep_as_local(
        &mut self,
        profile: FirewallProfileId,
        expected_revision: u64,
    ) -> Result<FirewallProfile, LifecycleError> {
        let transaction = self.immediate()?;
        let found = profile_in(&transaction, profile)?
            .ok_or_else(|| LifecycleError::missing(PROFILE, profile))?;
        match found.source {
            ProfileSource::Hub { .. } => return Err(LifecycleError::StillOnHub(found.name)),
            _ if found.revision != expected_revision => {
                return Err(LifecycleError::Changed(PROFILE));
            }
            ProfileSource::Local => return Ok(found),
            ProfileSource::Detached { .. } => (),
        }
        transaction.execute(
            "UPDATE computer_firewall_profiles SET source = 'local', hub = NULL, tenure = NULL, \
                 hub_profile_id = NULL, digest = NULL WHERE profile_id = ?1",
            [profile.get()],
        )?;
        let kept = profile_in(&transaction, profile)?
            .ok_or_else(|| LifecycleError::missing(PROFILE, profile))?;
        transaction.commit()?;
        Ok(kept)
    }

    pub fn remove_profile(
        &mut self,
        profile: FirewallProfileId,
        expected_revision: u64,
    ) -> Result<(), LifecycleError> {
        let transaction = self.immediate()?;
        let found = profile_in(&transaction, profile)?
            .ok_or_else(|| LifecycleError::missing(PROFILE, profile))?;
        local_only(&found, false)?;
        if found.revision != expected_revision {
            return Err(LifecycleError::Changed(PROFILE));
        }
        let references: Vec<Reference> = followers(&transaction, profile)?
            .into_iter()
            .map(Reference::Follows)
            .collect();
        if !references.is_empty() {
            return Err(LifecycleError::Referenced(references));
        }
        transaction.execute(
            "DELETE FROM computer_firewall_profiles WHERE profile_id = ?1",
            [profile.get()],
        )?;
        transaction.commit()?;
        Ok(())
    }
}

/// Refuses a change to a hub's copy, or an edit of a detached one.
fn local_only(profile: &FirewallProfile, editing: bool) -> Result<(), LifecycleError> {
    match profile.source {
        ProfileSource::Hub { .. } => Err(LifecycleError::HubProfile(profile.name.clone())),
        ProfileSource::Detached { .. } if editing => {
            Err(LifecycleError::DetachedProfile(profile.name.clone()))
        }
        _ => Ok(()),
    }
}

fn replace_policy(
    connection: &Connection,
    profile: FirewallProfileId,
    expected_revision: u64,
    reviewed: &[ComputerId],
    policy: &str,
    now_ms: u64,
) -> Result<(), LifecycleError> {
    if followers(connection, profile)? != reviewed {
        return Err(LifecycleError::Changed(PROFILE));
    }
    let changed = connection.execute(
        "UPDATE computer_firewall_profiles SET policy = ?3, revision = revision + 1, \
             updated_ms = ?4 \
         WHERE profile_id = ?1 AND revision = ?2",
        params![
            profile.get(),
            to_i64(expected_revision, PROFILE_REVISION_FIELD)?,
            policy,
            to_i64(now_ms, PROFILE_UPDATED_FIELD)?,
        ],
    )?;
    if changed == 0 {
        return Err(match profile_in(connection, profile)? {
            Some(_) => LifecycleError::Changed(PROFILE),
            None => LifecycleError::missing(PROFILE, profile),
        });
    }
    connection.execute(
        "UPDATE computer_lifecycles SET firewall_revision = firewall_revision + 1, \
             mirror_policy = NULL \
         WHERE firewall_profile = ?1",
        [profile.get()],
    )?;
    Ok(())
}

fn profiles_in(connection: &Connection) -> Result<Vec<FirewallProfile>, LifecycleError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {PROFILE_COLUMNS} FROM computer_firewall_profiles ORDER BY name"
    ))?;
    let mut rows = statement.query([])?;
    let mut profiles = Vec::new();
    while let Some(row) = rows.next()? {
        profiles.push(profile_row(row)?);
    }
    Ok(profiles)
}

/// Detaches each hub's copy `detaching` picks, answering them as they were.
fn detach_in(
    connection: &Connection,
    detaching: impl Fn(&ProfileSource) -> bool,
) -> Result<Vec<FirewallProfile>, LifecycleError> {
    let detached: Vec<FirewallProfile> = profiles_in(connection)?
        .into_iter()
        .filter(|profile| detaching(&profile.source))
        .collect();
    for profile in &detached {
        connection.execute(
            "UPDATE computer_firewall_profiles SET source = 'detached', tenure = NULL \
             WHERE profile_id = ?1",
            [profile.id.get()],
        )?;
    }
    Ok(detached)
}

/// `wanted` when no other profile than `except` holds it, else `wanted (hub)`, else the name with
/// the hub's id of the profile.
fn free_name(
    connection: &Connection,
    wanted: &str,
    profile: HubFirewallProfileId,
    except: Option<FirewallProfileId>,
) -> Result<String, LifecycleError> {
    let mut taken = connection.prepare_cached(
        "SELECT 1 FROM computer_firewall_profiles WHERE name = ?1 AND profile_id IS NOT ?2",
    )?;
    let except = except.map(FirewallProfileId::get);
    for name in [
        wanted.to_owned(),
        format!("{wanted}{HUB_SUFFIX}"),
        format!("{wanted} ({profile})"),
    ] {
        if !taken.exists(params![name, except])? {
            return Ok(name);
        }
    }
    Err(LifecycleError::NameTaken {
        what: PROFILE,
        name: wanted.to_owned(),
    })
}

fn mirror_in(
    connection: &Connection,
    hub: &str,
    tenure: &str,
    mirror: &HubMirror,
    now_ms: u64,
) -> Result<MirrorPlan, LifecycleError> {
    let profile = mirror.profile.to_string();
    let held = connection
        .prepare_cached(&format!(
            "SELECT {PROFILE_COLUMNS} FROM computer_firewall_profiles \
             WHERE hub_profile_id = ?1 AND hub = ?2"
        ))?
        .query_row([profile.as_str(), hub], |row| Ok(profile_row(row)))
        .optional()?
        .transpose()?;
    let adopted = match (&held, mirror.adopt) {
        (None, Some((local, revision))) => profile_in(connection, local)?
            .filter(|found| found.source == ProfileSource::Local && found.revision == revision),
        _ => None,
    };
    let row = match held.as_ref().or(adopted.as_ref()) {
        Some(found) => {
            let name = free_name(connection, &mirror.name, mirror.profile, Some(found.id))?;
            let digest = if adopted.is_some() {
                Some(mirror.digest.as_str())
            } else {
                found.digest.as_deref()
            };
            connection.execute(
                "UPDATE computer_firewall_profiles SET name = ?2, source = 'hub', hub = ?3, \
                     tenure = ?4, hub_profile_id = ?5, digest = ?6 WHERE profile_id = ?1",
                params![found.id.get(), name, hub, tenure, profile, digest],
            )?;
            found.id
        }
        None => {
            let name = free_name(connection, &mirror.name, mirror.profile, None)?;
            connection.execute(
                "INSERT INTO computer_firewall_profiles (name, policy, revision, updated_ms, \
                     source, hub, tenure, hub_profile_id, digest) \
                 VALUES (?1, ?2, ?3, ?4, 'hub', ?5, ?6, ?7, ?8)",
                params![
                    name,
                    mirror.policy,
                    to_i64(FIRST_REVISION, PROFILE_REVISION_FIELD)?,
                    to_i64(now_ms, PROFILE_UPDATED_FIELD)?,
                    hub,
                    tenure,
                    profile,
                    mirror.digest,
                ],
            )?;
            FirewallProfileId(connection.last_insert_rowid())
        }
    };
    let saved =
        profile_in(connection, row)?.ok_or_else(|| LifecycleError::missing(PROFILE, row))?;
    Ok(match (held, adopted) {
        (_, Some(_)) => MirrorPlan::Adopted(saved),
        (None, None) => MirrorPlan::Created(saved),
        (Some(_), None) if saved.digest.as_deref() == Some(mirror.digest.as_str()) => {
            MirrorPlan::Current(saved)
        }
        (Some(_), None) => MirrorPlan::Changed(saved),
    })
}

fn followers(
    connection: &Connection,
    profile: FirewallProfileId,
) -> Result<Vec<ComputerId>, LifecycleError> {
    computers_where(
        connection,
        "SELECT computer_id FROM computer_lifecycles WHERE firewall_profile = ?1 \
         ORDER BY computer_id",
        profile.get(),
    )
}

fn firewall_in(
    connection: &Connection,
    computer: ComputerId,
) -> Result<Option<Firewall>, LifecycleError> {
    connection
        .prepare_cached(
            "SELECT l.firewall_profile, coalesce(p.policy, l.firewall_policy), \
                 l.firewall_revision, l.firewall_applied, l.firewall_applied_boot, l.mirror_policy \
             FROM computer_lifecycles l \
             LEFT JOIN computer_firewall_profiles p ON p.profile_id = l.firewall_profile \
             WHERE l.computer_id = ?1 AND l.firewall_revision > 0",
        )?
        .query_row([computer.to_string()], |row| Ok(firewall_row(row)))
        .optional()?
        .transpose()
}

fn firewall_row(row: &Row<'_>) -> Result<Firewall, LifecycleError> {
    let applied_boot: Option<i64> = row.get(4)?;
    Ok(Firewall {
        profile: row.get::<_, Option<i64>>(0)?.map(FirewallProfileId),
        policy: row.get(1)?,
        mirror_policy: row.get(5)?,
        revision: from_i64(row.get(2)?, REVISION_FIELD)?,
        applied_revision: from_i64(row.get(3)?, APPLIED_FIELD)?,
        applied_boot: applied_boot
            .map(|boot| from_i64(boot, APPLIED_BOOT_FIELD))
            .transpose()?,
    })
}

fn profile_in(
    connection: &Connection,
    profile: FirewallProfileId,
) -> Result<Option<FirewallProfile>, LifecycleError> {
    connection
        .prepare_cached(&format!(
            "SELECT {PROFILE_COLUMNS} FROM computer_firewall_profiles WHERE profile_id = ?1"
        ))?
        .query_row([profile.get()], |row| Ok(profile_row(row)))
        .optional()?
        .transpose()
}

fn profile_row(row: &Row<'_>) -> Result<FirewallProfile, LifecycleError> {
    let source: String = row.get(5)?;
    let hub: Option<String> = row.get(6)?;
    let tenure: Option<String> = row.get(7)?;
    let profile = row
        .get::<_, Option<String>>(8)?
        .map(|id| {
            id.parse::<HubFirewallProfileId>()
                .map_err(|error: IdParseError| corrupt(HUB_PROFILE_FIELD, error.to_string()))
        })
        .transpose()?;
    let source = match (source.as_str(), hub, tenure, profile) {
        (LOCAL, _, _, _) => ProfileSource::Local,
        (HUB, Some(hub), Some(tenure), Some(profile)) => ProfileSource::Hub {
            hub,
            tenure,
            profile,
        },
        (DETACHED, Some(hub), _, Some(profile)) => ProfileSource::Detached { hub, profile },
        _ => return Err(corrupt(PROFILE_SOURCE_FIELD, source).into()),
    };
    Ok(FirewallProfile {
        id: FirewallProfileId(row.get(0)?),
        name: row.get(1)?,
        policy: row.get(2)?,
        revision: from_i64(row.get(3)?, PROFILE_REVISION_FIELD)?,
        updated_ms: from_i64(row.get(4)?, PROFILE_UPDATED_FIELD)?,
        source,
        digest: row.get(9)?,
    })
}

fn corrupt(field: &'static str, reason: String) -> SessionError {
    SessionError::CorruptDatabaseValue { field, reason }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{FirewallSource, HUB_SUFFIX, HubMirror, MirrorPlan, ProfileSource};
    use crate::computers::tests::{claim, fixture, record};
    use crate::computers::{ComputerStore, LifecycleError, Origin, Reference};
    use crate::id::{ComputerId, HubFirewallProfileId};
    use crate::spaces::GENERAL;

    const HUB: &str = "node_hub";
    const TENURE: &str = "tenure-one";
    const OTHER_TENURE: &str = "tenure-two";
    const OTHER_HUB: &str = "node_other_hub";

    const OFFLINE: &str = r#"{"mode":"offline"}"#;
    const INTERNET: &str = r#"{"mode":"internet"}"#;
    const PACKAGES: &str = r#"{"mode":"restricted","rules":["deb.debian.org:443"]}"#;
    const PROFILE_NAME: &str = "packages";
    const OTHER_NAME: &str = "mirrors";
    const NOW: u64 = 9_000;

    fn running(store: &mut ComputerStore, name: &str) -> (ComputerId, u64) {
        let created = store
            .insert_as(
                &record(name),
                &Origin::Independent { from: None },
                GENERAL,
                &claim(),
            )
            .unwrap();
        store.finish(&created, true).unwrap();
        (created.computer, created.boot)
    }

    #[test]
    fn a_confirmation_counts_only_for_the_current_boot_and_a_saved_revision() {
        let (_temp, mut store) = fixture();
        let (computer, boot) = running(&mut store, "web");
        assert_eq!(store.firewall(computer).unwrap(), None);
        let offline = store
            .set_firewall(computer, 0, &FirewallSource::Own(OFFLINE.to_owned()))
            .unwrap();
        let internet = store
            .set_firewall(computer, offline, &FirewallSource::Own(INTERNET.to_owned()))
            .unwrap();

        assert!(matches!(
            store.set_firewall(computer, offline, &FirewallSource::Own(OFFLINE.to_owned())),
            Err(LifecycleError::Changed(_))
        ));
        assert!(matches!(
            store.confirm_firewall(computer, boot + 1, internet),
            Err(LifecycleError::Changed(_))
        ));
        assert!(matches!(
            store.confirm_firewall(computer, boot, internet + 1),
            Err(LifecycleError::Changed(_))
        ));
        assert!(!store.confirm_firewall(computer, boot, offline).unwrap());
        assert!(store.confirm_firewall(computer, boot, internet).unwrap());
        assert!(store.confirm_firewall(computer, boot, offline).unwrap());
        let saved = store.firewall(computer).unwrap().unwrap();
        assert_eq!(saved.policy, INTERNET);
        assert!(saved.enforced(boot));
        assert!(!saved.enforced(boot + 1));
    }

    fn mirror(profile: HubFirewallProfileId, name: &str, policy: &str) -> HubMirror {
        HubMirror {
            profile,
            name: name.to_owned(),
            policy: policy.to_owned(),
            digest: policy.to_owned(),
            adopt: None,
        }
    }

    #[test]
    fn a_hub_copy_takes_a_free_name_refuses_local_edits_and_detaches_when_withdrawn() {
        let (_temp, mut store) = fixture();
        let local = store.create_profile(PROFILE_NAME, OFFLINE, NOW).unwrap();
        let hub_profile = HubFirewallProfileId::generate();
        let synced = store
            .sync_mirrors(
                HUB,
                TENURE,
                &[mirror(hub_profile, PROFILE_NAME, INTERNET)],
                &[],
                NOW,
            )
            .unwrap();
        let [MirrorPlan::Created(copy)] = synced.plans.as_slice() else {
            panic!("{synced:?}");
        };

        assert_eq!(copy.name, format!("{PROFILE_NAME}{HUB_SUFFIX}"));
        assert!(matches!(
            store.update_profile(copy.id, copy.revision, &[], OFFLINE, NOW),
            Err(LifecycleError::HubProfile(_))
        ));
        assert!(matches!(
            store.remove_profile(copy.id, copy.revision),
            Err(LifecycleError::HubProfile(_))
        ));
        assert!(matches!(
            store.keep_as_local(copy.id, copy.revision),
            Err(LifecycleError::StillOnHub(_))
        ));
        assert_eq!(
            store.keep_as_local(local.id, local.revision).unwrap(),
            local
        );
        let again = store
            .sync_mirrors(
                HUB,
                TENURE,
                &[mirror(hub_profile, PROFILE_NAME, PACKAGES)],
                &[],
                NOW,
            )
            .unwrap();
        assert!(
            matches!(again.plans.as_slice(), [MirrorPlan::Changed(changed)] if changed.policy == INTERNET)
        );
        store
            .update_mirror(copy.id, copy.revision, &[], PACKAGES, PACKAGES, NOW)
            .unwrap();
        let current = store
            .sync_mirrors(
                HUB,
                TENURE,
                &[mirror(hub_profile, PROFILE_NAME, PACKAGES)],
                &[],
                NOW,
            )
            .unwrap();
        assert!(matches!(current.plans.as_slice(), [MirrorPlan::Current(_)]));

        let withdrawn = store.sync_mirrors(HUB, TENURE, &[], &[], NOW).unwrap();

        assert_eq!(
            withdrawn
                .detached
                .iter()
                .map(|profile| profile.id)
                .collect::<Vec<_>>(),
            [copy.id]
        );
        let detached = store.profile(copy.id).unwrap().unwrap();
        assert_eq!(
            detached.source,
            ProfileSource::Detached {
                hub: HUB.to_owned(),
                profile: hub_profile
            }
        );
        assert_eq!(detached.policy, PACKAGES);
        assert!(matches!(
            store.update_profile(detached.id, detached.revision, &[], OFFLINE, NOW),
            Err(LifecycleError::DetachedProfile(_))
        ));
        let kept = store.keep_as_local(detached.id, detached.revision).unwrap();
        assert_eq!(kept.source, ProfileSource::Local);
        store
            .update_profile(kept.id, kept.revision, &[], OFFLINE, NOW)
            .unwrap();
        assert_eq!(store.profile(local.id).unwrap().unwrap().policy, OFFLINE);
    }

    #[test]
    fn firewall_revisions_move_when_a_hub_copy_is_renamed_detached_or_kept() {
        let (_temp, mut store) = fixture();
        let hub_profile = HubFirewallProfileId::generate();
        let sync = |store: &mut ComputerStore, mirrors: &[HubMirror]| {
            store.sync_mirrors(HUB, TENURE, mirrors, &[], NOW).unwrap();
            store.firewall_revisions().unwrap()
        };
        let copied = sync(&mut store, &[mirror(hub_profile, PROFILE_NAME, OFFLINE)]);
        let copy = store.profiles().unwrap().remove(0);

        let renamed = sync(&mut store, &[mirror(hub_profile, OTHER_NAME, OFFLINE)]);
        let detached = sync(&mut store, &[]);
        store.keep_as_local(copy.id, copy.revision).unwrap();
        let kept = store.firewall_revisions().unwrap();

        assert_ne!(renamed, copied);
        assert_ne!(detached, renamed);
        assert_ne!(kept, detached);
    }

    #[test]
    fn a_local_profile_imported_to_the_hub_becomes_its_copy_in_place() {
        let (_temp, mut store) = fixture();
        let (follower, _) = running(&mut store, "web");
        let local = store.create_profile(PROFILE_NAME, OFFLINE, NOW).unwrap();
        store
            .set_firewall(
                follower,
                0,
                &FirewallSource::Profile {
                    id: local.id,
                    revision: local.revision,
                },
            )
            .unwrap();
        let hub_profile = HubFirewallProfileId::generate();
        let adopting = HubMirror {
            adopt: Some((local.id, local.revision)),
            ..mirror(hub_profile, PROFILE_NAME, OFFLINE)
        };

        let synced = store
            .sync_mirrors(HUB, TENURE, &[adopting], &[], NOW)
            .unwrap();

        let [MirrorPlan::Adopted(copy)] = synced.plans.as_slice() else {
            panic!("{synced:?}");
        };
        assert_eq!((copy.id, copy.name.as_str()), (local.id, PROFILE_NAME));
        assert_eq!(store.profiles().unwrap().len(), 1);
        assert_eq!(
            store.firewall(follower).unwrap().unwrap().profile,
            Some(local.id)
        );
        assert!(matches!(copy.source, ProfileSource::Hub { .. }));
    }

    #[test_case(&[(HUB, TENURE)], false ; "same_tenure")]
    #[test_case(&[(HUB, OTHER_TENURE)], true ; "another_tenure")]
    #[test_case(&[], true ; "unmanaged")]
    fn a_change_of_management_detaches_the_old_hubs_copies(kept: &[(&str, &str)], detached: bool) {
        let (_temp, mut store) = fixture();
        let profile = HubFirewallProfileId::generate();
        store
            .sync_mirrors(
                HUB,
                TENURE,
                &[mirror(profile, PROFILE_NAME, OFFLINE)],
                &[],
                NOW,
            )
            .unwrap();

        let gone = store.detach_mirrors(kept).unwrap();

        assert_eq!(gone.len(), usize::from(detached));
    }

    #[test]
    fn a_sync_of_one_hub_leaves_another_hubs_copies() {
        let (_temp, mut store) = fixture();
        let profile = HubFirewallProfileId::generate();
        store
            .sync_mirrors(
                HUB,
                TENURE,
                &[mirror(profile, PROFILE_NAME, OFFLINE)],
                &[],
                NOW,
            )
            .unwrap();

        let other = store
            .sync_mirrors(OTHER_HUB, OTHER_TENURE, &[], &[], NOW)
            .unwrap();

        assert!(other.detached.is_empty());
    }

    #[test]
    fn another_hub_giving_the_same_profile_id_never_takes_over_a_copy() {
        let (_temp, mut store) = fixture();
        let profile = HubFirewallProfileId::generate();
        store
            .sync_mirrors(
                HUB,
                TENURE,
                &[mirror(profile, PROFILE_NAME, OFFLINE)],
                &[],
                NOW,
            )
            .unwrap();

        let other = store
            .sync_mirrors(
                OTHER_HUB,
                OTHER_TENURE,
                &[mirror(profile, PROFILE_NAME, INTERNET)],
                &[],
                NOW,
            )
            .unwrap();

        let [MirrorPlan::Created(_)] = other.plans.as_slice() else {
            panic!("{other:?}");
        };
        let sources = store
            .profiles()
            .unwrap()
            .into_iter()
            .map(|copy| (copy.source, copy.policy))
            .collect::<Vec<_>>();
        assert_eq!(sources.len(), 2);
        assert!(sources.iter().any(|(source, policy)| policy == OFFLINE
            && matches!(source, ProfileSource::Hub { hub, .. } if hub == HUB)));
    }

    #[test]
    fn replacing_a_profile_does_not_restore_an_old_edit_target() {
        let (_temp, mut store) = fixture();
        let old = store.create_profile(PROFILE_NAME, OFFLINE, NOW).unwrap();
        store.remove_profile(old.id, old.revision).unwrap();
        let new = store.create_profile(PROFILE_NAME, OFFLINE, NOW).unwrap();
        assert_ne!(old.id, new.id);
        assert!(
            store
                .update_profile(old.id, old.revision, &[], INTERNET, NOW)
                .is_err()
        );
    }

    #[test]
    fn a_profile_edit_moves_each_follower_and_a_followed_profile_stays() {
        let (_temp, mut store) = fixture();
        let (follower, boot) = running(&mut store, "web");
        let (own, _) = running(&mut store, "own");
        let profile = store.create_profile(PROFILE_NAME, OFFLINE, NOW).unwrap();
        let followed = store
            .set_firewall(
                follower,
                0,
                &FirewallSource::Profile {
                    id: profile.id,
                    revision: profile.revision,
                },
            )
            .unwrap();
        store
            .set_firewall(own, 0, &FirewallSource::Own(INTERNET.to_owned()))
            .unwrap();
        store.confirm_firewall(follower, boot, followed).unwrap();

        assert!(matches!(
            store.update_profile(profile.id, profile.revision, &[], INTERNET, NOW),
            Err(LifecycleError::Changed(_))
        ));
        store
            .update_profile(profile.id, profile.revision, &[follower], PACKAGES, NOW)
            .unwrap();

        assert!(matches!(
            store.set_firewall(
                own,
                1,
                &FirewallSource::Profile {
                    id: profile.id,
                    revision: profile.revision
                }
            ),
            Err(LifecycleError::Changed(_))
        ));
        let saved = store.firewall(follower).unwrap().unwrap();
        assert_eq!(
            (saved.policy.as_str(), saved.revision),
            (PACKAGES, followed + 1)
        );
        assert!(!saved.enforced(boot));
        assert_eq!(store.firewall(own).unwrap().unwrap().policy, INTERNET);
        assert!(matches!(
            store.update_profile(profile.id, profile.revision, &[follower], OFFLINE, NOW),
            Err(LifecycleError::Changed(_))
        ));
        assert!(matches!(
            store.remove_profile(profile.id, profile.revision + 1),
            Err(LifecycleError::Referenced(references)) if references == [Reference::Follows(follower)]
        ));
    }
}
