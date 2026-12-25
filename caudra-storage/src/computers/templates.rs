use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, params};
use serde::{Deserialize, Serialize};

use super::lifecycle::{
    BootPurpose, Claim, ComputerKind, Intent, Lease, LifecycleError, Reference, TEMPLATE, claim_in,
    held, insert_draft, release, required,
};
use super::{
    ComputerRecord, ComputerStore, SPACE_ACTOR, TemplateSource, insert_record, mirrors,
    parse_computer_id,
};
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::ComputerId;
use crate::sessions::{SessionError, deserialize_json, from_i64, to_i64};
use crate::spaces::{self, GENERAL, ItemKind};

pub(super) const SYSTEM: &str = "template system";
pub(super) const LAUNCH: &str = "be launched";
const SEAL: &str = "be sealed into a template system";
const BUILD_ON: &str = "be built on";
const MARK_TESTED: &str = "be marked tested";
const PUBLISH: &str = "be published";
const BE_CURRENT: &str = "become the current version";
const RETIRE: &str = "be retired again";
const FORGET: &str = "be forgotten before it is retired";
const VERSION_FIELD: &str = "computer_template_systems.version";
const SYSTEM_COLUMNS: &str = "system_id, template_id, version, state, artifact, parent_id, \
     size_bytes, notes, sealed_ms, published_ms, kept_for_pinned";
const TEMPLATE_COLUMNS: &str = "template_id, name, current_version, revision, created_ms, source";
const TEMPLATE_ID_FIELD: &str = "computer_templates.template_id";
const SYSTEM_TEMPLATE_FIELD: &str = "computer_template_systems.template_id";
const STATE_FIELD: &str = "computer_template_systems.state";
const SIZE_FIELD: &str = "computer_template_systems.size_bytes";
const SEALED_FIELD: &str = "computer_template_systems.sealed_ms";
const PUBLISHED_FIELD: &str = "computer_template_systems.published_ms";
const CURRENT_FIELD: &str = "computer_templates.current_version";
const TEMPLATE_REVISION_FIELD: &str = "computer_templates.revision";
const TEMPLATE_CREATED_FIELD: &str = "computer_templates.created_ms";
const REFERENCE_FIELD: &str = "computer_lifecycles.computer_id";

text_enum! {
    SystemState as "template system state" {
        Candidate = "candidate",
        Tested = "tested",
        Published = "published",
        Stale = "stale",
        Retired = "retired",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SystemId(pub(super) i64);

impl SystemId {
    pub fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for SystemId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    #[serde(default)]
    pub source: TemplateSource,
    pub id: ComputerId,
    pub name: String,
    pub current: Option<u32>,
    pub revision: u64,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSystem {
    #[serde(default)]
    pub kept_for_pinned: bool,
    pub id: SystemId,
    pub template: ComputerId,
    pub version: Option<u32>,
    pub state: SystemState,
    pub artifact: String,
    pub parent: Option<SystemId>,
    pub size_bytes: u64,
    pub notes: String,
    pub sealed_ms: u64,
    pub published_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    pub artifact: String,
    pub parent: Option<SystemId>,
    pub size_bytes: u64,
    pub sealed_ms: u64,
}

impl ComputerStore {
    pub fn create_template(
        &mut self,
        draft: &ComputerRecord,
        name: &str,
        claim: &Claim,
    ) -> Result<(Template, Lease), LifecycleError> {
        let transaction = self.immediate()?;
        if template_named(&transaction, name)? {
            return Err(LifecycleError::NameTaken {
                what: TEMPLATE,
                name: name.to_owned(),
            });
        }
        insert_record(&transaction, draft, GENERAL)?;
        transaction.execute(
            "INSERT INTO computer_templates (template_id, name, last_version, revision, created_ms) \
             VALUES (?1, ?2, 0, 0, ?3)",
            params![
                draft.id.to_string(),
                name,
                to_i64(draft.created_ms, TEMPLATE_CREATED_FIELD)?
            ],
        )?;
        insert_draft(&transaction, draft.id)?;
        let lease = claim_in(
            &transaction,
            &required(&transaction, draft.id)?,
            Intent::Create,
            claim,
            BootPurpose::Maintenance,
        )?;
        let template = template_required(&transaction, draft.id)?;
        transaction.commit()?;
        Ok((template, lease))
    }

    pub fn template(&self, template: ComputerId) -> Result<Option<Template>, LifecycleError> {
        template_in(self.database.connection(), template)
    }

    pub fn templates(&self) -> Result<Vec<Template>, LifecycleError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {TEMPLATE_COLUMNS} FROM computer_templates ORDER BY created_ms, template_id"
        ))?;
        let mut rows = statement.query([])?;
        let mut templates = Vec::new();
        while let Some(row) = rows.next()? {
            templates.push(template_row(row)?);
        }
        Ok(templates)
    }

    pub fn system(&self, system: SystemId) -> Result<Option<TemplateSystem>, LifecycleError> {
        system_in(self.database.connection(), system)
    }

    pub fn systems(&self, template: ComputerId) -> Result<Vec<TemplateSystem>, LifecycleError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {SYSTEM_COLUMNS} FROM computer_template_systems WHERE template_id = ?1 \
             ORDER BY system_id"
        ))?;
        let mut rows = statement.query([template.to_string()])?;
        let mut systems = Vec::new();
        while let Some(row) = rows.next()? {
            systems.push(system_row(row)?);
        }
        Ok(systems)
    }

    pub fn seal(&mut self, lease: &Lease, sealed: &Sealed) -> Result<SystemId, LifecycleError> {
        let transaction = self.immediate()?;
        let lifecycle = held(&transaction, lease)?;
        if lifecycle.kind != ComputerKind::Draft || lease.intent != Intent::Capture {
            return Err(LifecycleError::Kind {
                kind: lifecycle.kind,
                action: SEAL,
            });
        }
        if let Some(parent) = sealed.parent {
            let found = system_in(&transaction, parent)?
                .filter(|found| found.template == lease.computer)
                .ok_or_else(|| LifecycleError::missing(SYSTEM, parent))?;
            if found.state == SystemState::Retired {
                return Err(LifecycleError::State {
                    system: parent,
                    state: found.state,
                    action: BUILD_ON,
                });
            }
        }
        stale_candidates(&transaction, lease.computer)?;
        transaction.execute(
            "INSERT INTO computer_template_systems (template_id, state, artifact, parent_id, \
                 size_bytes, notes, sealed_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, '', ?6)",
            params![
                lease.computer.to_string(),
                SystemState::Candidate.as_str(),
                sealed.artifact,
                sealed.parent.map(SystemId::get),
                to_i64(sealed.size_bytes, SIZE_FIELD)?,
                to_i64(sealed.sealed_ms, SEALED_FIELD)?,
            ],
        )?;
        let system = SystemId(transaction.last_insert_rowid());
        release(&transaction, &lifecycle, None)?;
        touch(&transaction, lease.computer)?;
        transaction.commit()?;
        Ok(system)
    }

    pub fn mark_tested(
        &mut self,
        template: ComputerId,
        expected_revision: u64,
        system: SystemId,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        expect_state(
            &transaction,
            template,
            system,
            SystemState::Candidate,
            MARK_TESTED,
        )?;
        let revision = bump(&transaction, template, expected_revision)?;
        set_state(&transaction, system, SystemState::Tested)?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn publish(
        &mut self,
        template: ComputerId,
        expected_revision: u64,
        system: SystemId,
        notes: &str,
        now_ms: u64,
    ) -> Result<u32, LifecycleError> {
        let transaction = self.immediate()?;
        expect_state(&transaction, template, system, SystemState::Tested, PUBLISH)?;
        bump(&transaction, template, expected_revision)?;
        let version: u32 = transaction.query_row(
            "UPDATE computer_templates SET last_version = last_version + 1, \
                 current_version = last_version + 1 \
             WHERE template_id = ?1 RETURNING last_version",
            [template.to_string()],
            |row| row.get(0),
        )?;
        transaction.execute(
            "UPDATE computer_template_systems SET state = ?2, version = ?3, notes = ?4, \
                 published_ms = ?5 \
             WHERE system_id = ?1",
            params![
                system.get(),
                SystemState::Published.as_str(),
                version,
                notes,
                to_i64(now_ms, PUBLISHED_FIELD)?,
            ],
        )?;
        mirrors::enqueue(&transaction, template, Some(version))?;
        transaction.commit()?;
        Ok(version)
    }

    pub fn set_current(
        &mut self,
        template: ComputerId,
        expected_revision: u64,
        version: u32,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        let found = version_in(&transaction, template, version)?;
        if found.state != SystemState::Published {
            return Err(LifecycleError::State {
                system: found.id,
                state: found.state,
                action: BE_CURRENT,
            });
        }
        let revision = bump(&transaction, template, expected_revision)?;
        transaction.execute(
            "UPDATE computer_templates SET current_version = ?2 WHERE template_id = ?1",
            params![template.to_string(), version],
        )?;
        mirrors::enqueue(&transaction, template, Some(version))?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn references(&self, system: SystemId) -> Result<Vec<Reference>, LifecycleError> {
        references_in(self.database.connection(), system)
    }

    pub fn retire(
        &mut self,
        template: ComputerId,
        expected_revision: u64,
        system: SystemId,
    ) -> Result<String, LifecycleError> {
        let transaction = self.immediate()?;
        let found = system_of(&transaction, template, system)?;
        if found.state == SystemState::Retired {
            return Err(LifecycleError::State {
                system,
                state: found.state,
                action: RETIRE,
            });
        }
        let references = references_in(&transaction, system)?;
        if !references.is_empty() {
            return Err(LifecycleError::Referenced(references));
        }
        bump(&transaction, template, expected_revision)?;
        set_state(&transaction, system, SystemState::Retired)?;
        transaction.execute(
            "UPDATE computer_templates SET current_version = NULL \
             WHERE template_id = ?1 AND current_version = ?2",
            params![template.to_string(), found.version],
        )?;
        mirrors::enqueue(&transaction, template, None)?;
        transaction.commit()?;
        Ok(found.artifact)
    }

    pub fn forget(
        &mut self,
        template: ComputerId,
        expected_revision: u64,
        system: SystemId,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        expect_state(&transaction, template, system, SystemState::Retired, FORGET)?;
        let references = references_in(&transaction, system)?;
        if !references.is_empty() {
            return Err(LifecycleError::Referenced(references));
        }
        let revision = bump(&transaction, template, expected_revision)?;
        transaction.execute(
            "DELETE FROM computer_template_systems WHERE system_id = ?1",
            [system.get()],
        )?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn remove_template(
        &mut self,
        template: ComputerId,
        expected_revision: u64,
    ) -> Result<(), LifecycleError> {
        let transaction = self.immediate()?;
        let found = template_required(&transaction, template)?;
        if found.revision != expected_revision {
            return Err(LifecycleError::Changed(TEMPLATE));
        }
        if let Some(pending) = required(&transaction, template)?.pending
            && !matches!(pending.intent, Intent::Create | Intent::Discard)
        {
            return Err(LifecycleError::Busy {
                computer: template,
                intent: pending.intent,
            });
        }
        let mut references: Vec<Reference> = computers_where(
            &transaction,
            "SELECT computer_id FROM computer_lifecycles WHERE template_id = ?1 AND kind = 'linked'",
            template.to_string(),
        )?
        .into_iter()
        .map(Reference::Linked)
        .collect();
        references.extend(
            systems_in(&transaction, template)?
                .into_iter()
                .map(Reference::System),
        );
        if !references.is_empty() {
            return Err(LifecycleError::Referenced(references));
        }
        let id = template.to_string();
        transaction.execute(
            "DELETE FROM computer_lifecycles WHERE computer_id = ?1",
            [&id],
        )?;
        transaction.execute(
            "DELETE FROM computer_templates WHERE template_id = ?1",
            [&id],
        )?;
        transaction.execute("DELETE FROM computers WHERE computer_id = ?1", [&id])?;
        spaces::forget(&transaction, ItemKind::Computer, &id, SPACE_ACTOR)?;
        transaction.commit()?;
        Ok(())
    }
}

fn systems_in(
    connection: &Connection,
    template: ComputerId,
) -> Result<Vec<SystemId>, LifecycleError> {
    let mut statement = connection.prepare_cached(
        "SELECT system_id FROM computer_template_systems WHERE template_id = ?1 \
         ORDER BY system_id",
    )?;
    let ids = statement
        .query_map([template.to_string()], |row| row.get(0).map(SystemId))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

pub(super) fn stale_candidates(
    transaction: &Transaction<'_>,
    template: ComputerId,
) -> Result<(), LifecycleError> {
    let staled = transaction.execute(
        "UPDATE computer_template_systems SET state = ?2 \
         WHERE template_id = ?1 AND state IN (?3, ?4)",
        params![
            template.to_string(),
            SystemState::Stale.as_str(),
            SystemState::Candidate.as_str(),
            SystemState::Tested.as_str(),
        ],
    )?;
    if staled > 0 {
        touch(transaction, template)?;
    }
    Ok(())
}

pub(super) fn current_version(
    connection: &Connection,
    template: ComputerId,
) -> Result<Option<u32>, LifecycleError> {
    Ok(template_required(connection, template)?.current)
}

pub(super) fn published_version(
    connection: &Connection,
    template: ComputerId,
    version: u32,
) -> Result<TemplateSystem, LifecycleError> {
    let found = version_in(connection, template, version)?;
    match found.state {
        SystemState::Published => Ok(found),
        state => Err(LifecycleError::State {
            system: found.id,
            state,
            action: LAUNCH,
        }),
    }
}

pub(super) fn system_in(
    connection: &Connection,
    system: SystemId,
) -> Result<Option<TemplateSystem>, LifecycleError> {
    connection
        .prepare_cached(&format!(
            "SELECT {SYSTEM_COLUMNS} FROM computer_template_systems WHERE system_id = ?1"
        ))?
        .query_row([system.get()], |row| Ok(system_row(row)))
        .optional()?
        .transpose()
}

fn version_in(
    connection: &Connection,
    template: ComputerId,
    version: u32,
) -> Result<TemplateSystem, LifecycleError> {
    connection
        .prepare_cached(&format!(
            "SELECT {SYSTEM_COLUMNS} FROM computer_template_systems \
             WHERE template_id = ?1 AND version = ?2"
        ))?
        .query_row(params![template.to_string(), version], |row| {
            Ok(system_row(row))
        })
        .optional()?
        .transpose()?
        .ok_or_else(|| LifecycleError::missing(SYSTEM, format!("{template} v{version}")))
}

fn system_of(
    connection: &Connection,
    template: ComputerId,
    system: SystemId,
) -> Result<TemplateSystem, LifecycleError> {
    system_in(connection, system)?
        .filter(|found| found.template == template)
        .ok_or_else(|| LifecycleError::missing(SYSTEM, system))
}

fn expect_state(
    connection: &Connection,
    template: ComputerId,
    system: SystemId,
    needed: SystemState,
    action: &'static str,
) -> Result<(), LifecycleError> {
    let found = system_of(connection, template, system)?;
    match found.state == needed {
        true => Ok(()),
        false => Err(LifecycleError::State {
            system,
            state: found.state,
            action,
        }),
    }
}

fn set_state(
    transaction: &Transaction<'_>,
    system: SystemId,
    state: SystemState,
) -> Result<(), LifecycleError> {
    transaction.execute(
        "UPDATE computer_template_systems SET state = ?2 WHERE system_id = ?1",
        params![system.get(), state.as_str()],
    )?;
    Ok(())
}

pub(super) fn references_in(
    connection: &Connection,
    system: SystemId,
) -> Result<Vec<Reference>, LifecycleError> {
    let mut references = Vec::new();
    references.extend(
        computers_where(
            connection,
            "SELECT l.computer_id FROM computer_lifecycles l \
             JOIN computer_templates t ON t.template_id = l.template_id \
             JOIN computer_template_systems s \
                 ON s.template_id = t.template_id AND s.version = t.current_version \
             WHERE s.system_id = ?1 AND l.kind = 'linked' AND l.pinned_version IS NULL \
             ORDER BY l.computer_id",
            system.get(),
        )?
        .into_iter()
        .map(Reference::Follows),
    );
    references.extend(
        computers_where(
            connection,
            "SELECT l.computer_id FROM computer_lifecycles l JOIN computer_template_systems s \
                 ON l.template_id = s.template_id AND l.pinned_version = s.version \
             WHERE s.system_id = ?1 ORDER BY l.computer_id",
            system.get(),
        )?
        .into_iter()
        .map(Reference::Pinned),
    );
    references.extend(
        computers_where(
            connection,
            "SELECT computer_id FROM computer_lifecycles WHERE system_id = ?1 ORDER BY computer_id",
            system.get(),
        )?
        .into_iter()
        .map(Reference::Booted),
    );
    let mut derived = connection.prepare_cached(
        "SELECT system_id FROM computer_template_systems WHERE parent_id = ?1 ORDER BY system_id",
    )?;
    for child in derived.query_map([system.get()], |row| row.get(0).map(SystemId))? {
        references.push(Reference::Derived(child?));
    }
    Ok(references)
}

pub(super) fn computers_where(
    connection: &Connection,
    sql: &str,
    key: impl ToSql,
) -> Result<Vec<ComputerId>, LifecycleError> {
    let mut statement = connection.prepare_cached(sql)?;
    let mut rows = statement.query([key])?;
    let mut computers = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        computers.push(parse_computer_id(&id, REFERENCE_FIELD)?);
    }
    Ok(computers)
}

fn bump(
    transaction: &Transaction<'_>,
    template: ComputerId,
    expected_revision: u64,
) -> Result<u64, LifecycleError> {
    let revision = expected_revision + 1;
    let changed = transaction.execute(
        "UPDATE computer_templates SET revision = ?3 WHERE template_id = ?1 AND revision = ?2",
        params![
            template.to_string(),
            to_i64(expected_revision, TEMPLATE_REVISION_FIELD)?,
            to_i64(revision, TEMPLATE_REVISION_FIELD)?,
        ],
    )?;
    match changed {
        0 => Err(LifecycleError::Changed(TEMPLATE)),
        _ => Ok(revision),
    }
}

fn touch(transaction: &Transaction<'_>, template: ComputerId) -> Result<(), LifecycleError> {
    transaction.execute(
        "UPDATE computer_templates SET revision = revision + 1 WHERE template_id = ?1",
        [template.to_string()],
    )?;
    Ok(())
}

fn template_named(connection: &Connection, name: &str) -> Result<bool, LifecycleError> {
    Ok(connection
        .prepare_cached("SELECT 1 FROM computer_templates WHERE name = ?1")?
        .exists([name])?)
}

fn template_required(
    connection: &Connection,
    template: ComputerId,
) -> Result<Template, LifecycleError> {
    template_in(connection, template)?.ok_or_else(|| LifecycleError::missing(TEMPLATE, template))
}

pub(super) fn template_in(
    connection: &Connection,
    template: ComputerId,
) -> Result<Option<Template>, LifecycleError> {
    connection
        .prepare_cached(&format!(
            "SELECT {TEMPLATE_COLUMNS} FROM computer_templates WHERE template_id = ?1"
        ))?
        .query_row([template.to_string()], |row| Ok(template_row(row)))
        .optional()?
        .transpose()
}

fn template_row(row: &Row<'_>) -> Result<Template, LifecycleError> {
    let id: String = row.get(0)?;
    let current: Option<i64> = row.get(2)?;
    Ok(Template {
        source: deserialize_json(&row.get::<_, String>(5)?, "computer_templates.source")?,
        id: parse_computer_id(&id, TEMPLATE_ID_FIELD)?,
        name: row.get(1)?,
        current: current
            .map(|version| version_number(version, CURRENT_FIELD))
            .transpose()?,
        revision: from_i64(row.get(3)?, TEMPLATE_REVISION_FIELD)?,
        created_ms: from_i64(row.get(4)?, TEMPLATE_CREATED_FIELD)?,
    })
}

fn system_row(row: &Row<'_>) -> Result<TemplateSystem, LifecycleError> {
    let template: String = row.get(1)?;
    let version: Option<i64> = row.get(2)?;
    let published: Option<i64> = row.get(9)?;
    Ok(TemplateSystem {
        kept_for_pinned: row.get(10)?,
        id: SystemId(row.get(0)?),
        template: parse_computer_id(&template, SYSTEM_TEMPLATE_FIELD)?,
        version: version
            .map(|version| version_number(version, VERSION_FIELD))
            .transpose()?,
        state: parse_column(row, 3, STATE_FIELD)?,
        artifact: row.get(4)?,
        parent: row.get::<_, Option<i64>>(5)?.map(SystemId),
        size_bytes: from_i64(row.get(6)?, SIZE_FIELD)?,
        notes: row.get(7)?,
        sealed_ms: from_i64(row.get(8)?, SEALED_FIELD)?,
        published_ms: published
            .map(|published| from_i64(published, PUBLISHED_FIELD))
            .transpose()?,
    })
}

pub(super) fn version_number(version: i64, field: &'static str) -> Result<u32, SessionError> {
    u32::try_from(version).map_err(|_| SessionError::CorruptDatabaseValue {
        field,
        reason: version.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Sealed, SystemId, SystemState};
    use crate::computers::tests::{claim, fixture, record};
    use crate::computers::{
        BootPurpose, ComputerStore, Intent, Launch, Lease, LifecycleError, Mirror, MirrorStatus,
        Origin, Reference, TemplateSource,
    };
    use crate::id::ComputerId;
    use crate::spaces::GENERAL;

    const TEMPLATE_NAME: &str = "dev-tools";
    const DRAFT: &str = "dev-tools-draft";
    const LINKED: &str = "work";
    const ARTIFACT: &str = r#"{"snapshot":"one"}"#;
    const NEWER_ARTIFACT: &str = r#"{"snapshot":"two"}"#;
    const NOTES: &str = "adds rustup";
    const SIZE: u64 = 4_096;
    const NOW: u64 = 2_000;

    fn template(store: &mut ComputerStore) -> ComputerId {
        let (template, lease) = store
            .create_template(&record(DRAFT), TEMPLATE_NAME, &claim())
            .unwrap();
        store.finish(&lease, false).unwrap();
        template.id
    }

    fn revision(store: &ComputerStore, template: ComputerId) -> u64 {
        store.template(template).unwrap().unwrap().revision
    }

    fn begin(store: &mut ComputerStore, computer: ComputerId, intent: Intent) -> Lease {
        let revision = store.lifecycle(computer).unwrap().unwrap().revision;
        store.begin(computer, revision, intent, &claim()).unwrap()
    }

    fn seal(
        store: &mut ComputerStore,
        template: ComputerId,
        artifact: &str,
        parent: Option<SystemId>,
    ) -> SystemId {
        let lease = begin(store, template, Intent::Capture);
        let sealed = Sealed {
            artifact: artifact.to_owned(),
            parent,
            size_bytes: SIZE,
            sealed_ms: NOW,
        };
        store.seal(&lease, &sealed).unwrap()
    }

    fn publish(store: &mut ComputerStore, template: ComputerId, system: SystemId) -> u32 {
        store
            .mark_tested(template, revision(store, template), system)
            .unwrap();
        store
            .publish(template, revision(store, template), system, NOTES, NOW)
            .unwrap()
    }

    fn edit_draft(store: &mut ComputerStore, template: ComputerId) {
        let lease = begin(store, template, Intent::Start);
        store.finish(&lease, false).unwrap();
    }

    #[test]
    fn a_mirror_queues_publications_and_detaches_only_when_its_manager_changes() {
        let (_home, mut home) = fixture();
        let (_target, mut target) = fixture();
        let id = template(&mut home);
        let subscription = Mirror {
            node: LINKED.into(),
            versions: Vec::new(),
            synced: None,
            status: MirrorStatus::Synced,
            pending: Vec::new(),
            stopping: false,
            restart: None,
        };
        home.save_mirror(id, DRAFT, revision(&home, id), &subscription)
            .unwrap();
        let system = seal(&mut home, id, ARTIFACT, None);
        let version = publish(&mut home, id, system);
        let queued = &home.mirrors(id, None).unwrap()[0];
        assert_eq!(queued.status, MirrorStatus::Syncing);
        assert_eq!(queued.pending, [version]);
        let metadata = home.get(DRAFT).unwrap().unwrap();
        let saved = home.system(system).unwrap().unwrap();
        target
            .install_mirror(LINKED, DRAFT, DRAFT, &metadata, &saved, Some(version))
            .unwrap();
        assert!(target.lifecycle(id).unwrap().is_none());
        target.detach_unmanaged(DRAFT, Some(LINKED)).unwrap();
        assert!(matches!(
            target.template(id).unwrap().unwrap().source,
            TemplateSource::Mirror { .. }
        ));
        target.detach_unmanaged(DRAFT, None).unwrap();
        assert_eq!(
            target.template(id).unwrap().unwrap().source,
            TemplateSource::Detached
        );
        assert!(
            target
                .install_mirror(LINKED, DRAFT, DRAFT, &metadata, &saved, Some(version))
                .is_err()
        );
        let lease = linked(&mut target, id, None);
        assert_eq!(
            target.resolve(lease.computer).unwrap().unwrap().version,
            Some(version)
        );
    }

    fn linked(store: &mut ComputerStore, template: ComputerId, pinned: Option<u32>) -> Lease {
        store
            .insert_as(
                &record(LINKED),
                &Origin::Linked { template, pinned },
                GENERAL,
                &claim(),
            )
            .unwrap()
    }

    #[test]
    fn versions_number_up_and_a_linked_computer_follows_until_pinned() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let first = seal(&mut store, template, ARTIFACT, None);
        assert_eq!(publish(&mut store, template, first), 1);
        let created = linked(&mut store, template, None);
        assert_eq!(created.system, Some(first));
        store.finish(&created, false).unwrap();

        edit_draft(&mut store, template);
        let second = seal(&mut store, template, NEWER_ARTIFACT, Some(first));
        assert_eq!(publish(&mut store, template, second), 2);
        assert_eq!(store.template(template).unwrap().unwrap().current, Some(2));
        let computer = created.computer;
        assert_eq!(store.resolve(computer).unwrap().unwrap().id, second);

        let revision = store.lifecycle(computer).unwrap().unwrap().revision;
        store.set_pin(computer, revision, Some(1)).unwrap();
        let started = begin(&mut store, computer, Intent::Start);

        assert_eq!(started.system, Some(first));
        assert_eq!(started.boot, created.boot + 1);
        let system = store.system(first).unwrap().unwrap();
        assert_eq!(
            (system.version, system.state, system.artifact.as_str()),
            (Some(1), SystemState::Published, ARTIFACT)
        );
    }

    #[test]
    fn booting_the_draft_again_turns_its_candidate_stale() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let candidate = seal(&mut store, template, ARTIFACT, None);

        edit_draft(&mut store, template);
        let refused = store.mark_tested(template, revision(&store, template), candidate);

        assert!(matches!(
            refused,
            Err(LifecycleError::State { system, state: SystemState::Stale, .. }) if system == candidate
        ));
    }

    #[test]
    fn a_newer_seal_turns_the_tested_candidate_stale() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let tested = seal(&mut store, template, ARTIFACT, None);
        store
            .mark_tested(template, revision(&store, template), tested)
            .unwrap();

        seal(&mut store, template, NEWER_ARTIFACT, None);
        let refused = store.publish(template, revision(&store, template), tested, NOTES, NOW);

        assert!(matches!(
            refused,
            Err(LifecycleError::State {
                state: SystemState::Stale,
                ..
            })
        ));
    }

    #[test]
    fn only_a_tested_candidate_at_the_read_revision_is_published() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let candidate = seal(&mut store, template, ARTIFACT, None);
        let read = revision(&store, template);

        assert!(matches!(
            store.publish(template, read, candidate, NOTES, NOW),
            Err(LifecycleError::State {
                state: SystemState::Candidate,
                ..
            })
        ));
        store.mark_tested(template, read, candidate).unwrap();
        assert!(matches!(
            store.publish(template, read, candidate, NOTES, NOW),
            Err(LifecycleError::Changed(_))
        ));
    }

    #[test]
    fn a_system_is_retired_only_once_nothing_uses_it() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let first = seal(&mut store, template, ARTIFACT, None);
        publish(&mut store, template, first);
        let running = linked(&mut store, template, Some(1));
        store.finish(&running, true).unwrap();
        edit_draft(&mut store, template);
        let second = seal(&mut store, template, NEWER_ARTIFACT, Some(first));
        publish(&mut store, template, second);
        let computer = running.computer;

        assert!(matches!(
            store.retire(template, revision(&store, template), first),
            Err(LifecycleError::Referenced(references)) if references == [
                Reference::Pinned(computer),
                Reference::Booted(computer),
                Reference::Derived(second),
            ]
        ));
        assert_eq!(store.references(second).unwrap(), []);

        store
            .set_current(template, revision(&store, template), 1)
            .unwrap();
        let artifact = store
            .retire(template, revision(&store, template), second)
            .unwrap();
        store
            .forget(template, revision(&store, template), second)
            .unwrap();

        assert_eq!(artifact, NEWER_ARTIFACT);
        assert_eq!(store.system(second).unwrap(), None);
        let replacement = seal(&mut store, template, NEWER_ARTIFACT, Some(first));
        assert_ne!(replacement, second);
        assert_eq!(store.template(template).unwrap().unwrap().current, Some(1));
        assert_eq!(
            store.references(first).unwrap(),
            [
                Reference::Pinned(computer),
                Reference::Booted(computer),
                Reference::Derived(replacement)
            ]
        );
    }

    #[test]
    fn a_template_is_removed_with_its_draft_once_nothing_is_left() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let system = seal(&mut store, template, ARTIFACT, None);
        publish(&mut store, template, system);
        let created = linked(&mut store, template, None);
        store.finish(&created, false).unwrap();

        assert!(matches!(
            store.remove_template(template, revision(&store, template)),
            Err(LifecycleError::Referenced(references)) if references == [
                Reference::Linked(created.computer),
                Reference::System(system),
            ]
        ));

        assert_eq!(
            store.references(system).unwrap(),
            [Reference::Follows(created.computer)]
        );
        store.remove(LINKED).unwrap();
        store
            .retire(template, revision(&store, template), system)
            .unwrap();
        store
            .forget(template, revision(&store, template), system)
            .unwrap();
        assert_eq!(store.template(template).unwrap().unwrap().current, None);
        store
            .remove_template(template, revision(&store, template))
            .unwrap();

        assert_eq!(store.template(template).unwrap(), None);
        assert_eq!(store.get(DRAFT).unwrap(), None);
    }

    #[test]
    fn a_draft_that_never_finished_creating_can_be_removed_but_a_busy_one_cannot() {
        let (_temp, mut store) = fixture();
        let (unfinished, _lease) = store
            .create_template(&record(DRAFT), TEMPLATE_NAME, &claim())
            .unwrap();
        store
            .remove_template(unfinished.id, unfinished.revision)
            .unwrap();
        assert_eq!(store.get(DRAFT).unwrap(), None);

        let template = template(&mut store);
        begin(&mut store, template, Intent::Capture);
        assert!(matches!(
            store.remove_template(template, revision(&store, template)),
            Err(LifecycleError::Busy {
                intent: Intent::Capture,
                ..
            })
        ));
    }

    #[test]
    fn an_independent_copy_lets_go_of_its_system_once_created() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let system = seal(&mut store, template, ARTIFACT, None);
        publish(&mut store, template, system);

        let created = store
            .insert_as(
                &record(LINKED),
                &Origin::Independent { from: Some(system) },
                GENERAL,
                &claim(),
            )
            .unwrap();
        assert!(
            store
                .references(system)
                .unwrap()
                .contains(&Reference::Booted(created.computer))
        );
        store.finish(&created, true).unwrap();

        assert_eq!(
            store.lifecycle(created.computer).unwrap().unwrap().system,
            None
        );
        assert_eq!(store.references(system).unwrap(), []);
    }

    #[test]
    fn a_preview_boots_a_candidate_once_and_never_again() {
        let (_temp, mut store) = fixture();
        let template = template(&mut store);
        let candidate = seal(&mut store, template, ARTIFACT, None);
        let preview = Origin::Disposable {
            from: Some(candidate),
            launch: Launch::default(),
        };

        assert!(matches!(
            store.insert_as(
                &record(LINKED),
                &Origin::Independent {
                    from: Some(candidate)
                },
                GENERAL,
                &claim()
            ),
            Err(LifecycleError::State {
                state: SystemState::Candidate,
                ..
            })
        ));
        let created = store
            .insert_as(&record(LINKED), &preview, GENERAL, &claim())
            .unwrap();
        for id in [template, created.computer] {
            assert_eq!(
                store.lifecycle(id).unwrap().unwrap().boot_purpose,
                BootPurpose::Maintenance
            );
        }
        store.finish(&created, false).unwrap();

        let revision = store.lifecycle(created.computer).unwrap().unwrap().revision;
        assert!(matches!(
            store.begin(created.computer, revision, Intent::Start, &claim()),
            Err(LifecycleError::Kind { .. })
        ));
        assert_eq!(
            store.lifecycle(created.computer).unwrap().unwrap().system,
            Some(candidate)
        );
    }
}
