use std::fmt;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::ComputerStore;
use super::lifecycle::{COMPUTER, LifecycleError, Reference, required};
use super::templates::computers_where;
use crate::id::ComputerId;
use crate::sessions::{from_i64, to_i64};

const FIREWALL: &str = "firewall";
const PROFILE: &str = "firewall profile";
const PROFILE_COLUMNS: &str = "profile_id, name, policy, revision, updated_ms";
const REVISION_FIELD: &str = "computer_lifecycles.firewall_revision";
const APPLIED_FIELD: &str = "computer_lifecycles.firewall_applied";
const APPLIED_BOOT_FIELD: &str = "computer_lifecycles.firewall_applied_boot";
const PROFILE_REVISION_FIELD: &str = "computer_firewall_profiles.revision";
const PROFILE_UPDATED_FIELD: &str = "computer_firewall_profiles.updated_ms";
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
}

#[derive(Debug, PartialEq, Eq)]
pub struct FirewallRevision {
    id: String,
    revision: i64,
    applied: Option<i64>,
    boot: Option<i64>,
}

impl ComputerStore {
    pub fn firewall_revisions(&self) -> Result<Vec<FirewallRevision>, LifecycleError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT computer_id, firewall_revision, firewall_applied, firewall_applied_boot \
             FROM computer_lifecycles WHERE firewall_revision > 0 \
             UNION ALL SELECT CAST(profile_id AS TEXT), revision, NULL, NULL \
             FROM computer_firewall_profiles ORDER BY 1",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(FirewallRevision {
                id: row.get(0)?,
                revision: row.get(1)?,
                applied: row.get(2)?,
                boot: row.get(3)?,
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
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {PROFILE_COLUMNS} FROM computer_firewall_profiles ORDER BY name"
        ))?;
        let mut rows = statement.query([])?;
        let mut profiles = Vec::new();
        while let Some(row) = rows.next()? {
            profiles.push(profile_row(row)?);
        }
        Ok(profiles)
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
        if followers(&transaction, profile)? != reviewed {
            return Err(LifecycleError::Changed(PROFILE));
        }
        let changed = transaction.execute(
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
            return Err(match profile_in(&transaction, profile)? {
                Some(_) => LifecycleError::Changed(PROFILE),
                None => LifecycleError::missing(PROFILE, profile),
            });
        }
        transaction.execute(
            "UPDATE computer_lifecycles SET firewall_revision = firewall_revision + 1, mirror_policy = NULL \
             WHERE firewall_profile = ?1",
            [profile.get()],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn remove_profile(
        &mut self,
        profile: FirewallProfileId,
        expected_revision: u64,
    ) -> Result<(), LifecycleError> {
        let transaction = self.immediate()?;
        let found = profile_in(&transaction, profile)?
            .ok_or_else(|| LifecycleError::missing(PROFILE, profile))?;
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
    Ok(FirewallProfile {
        id: FirewallProfileId(row.get(0)?),
        name: row.get(1)?,
        policy: row.get(2)?,
        revision: from_i64(row.get(3)?, PROFILE_REVISION_FIELD)?,
        updated_ms: from_i64(row.get(4)?, PROFILE_UPDATED_FIELD)?,
    })
}

#[cfg(test)]
mod tests {
    use super::FirewallSource;
    use crate::computers::tests::{claim, fixture, record};
    use crate::computers::{ComputerStore, LifecycleError, Origin, Reference};
    use crate::id::ComputerId;

    const OFFLINE: &str = r#"{"mode":"offline"}"#;
    const INTERNET: &str = r#"{"mode":"internet"}"#;
    const PACKAGES: &str = r#"{"mode":"restricted","rules":["deb.debian.org:443"]}"#;
    const PROFILE_NAME: &str = "packages";
    const NOW: u64 = 9_000;

    fn running(store: &mut ComputerStore, name: &str) -> (ComputerId, u64) {
        let created = store
            .insert_as(&record(name), &Origin::Independent { from: None }, &claim())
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
