use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};

use super::templates::{
    LAUNCH, SYSTEM, SystemId, SystemState, TemplateSystem, current_version, published_version,
    stale_candidates, system_in, version_number,
};
use super::{ComputerRecord, ComputerStore, ComputerStoreError, insert_record, parse_computer_id};
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{ComputerId, SpaceId};
use crate::sessions::{SessionError, from_i64, to_i64};

pub(super) const COMPUTER: &str = "computer";
pub(super) const TEMPLATE: &str = "template";
const START_AGAIN: &str = "start again once it has booted";
const PIN: &str = "pin a template version";
const COLUMNS: &str = "computer_id, kind, template_id, pinned_version, system_id, boot, revision, \
     intent, intent_owner, intent_plan, intent_ms, launched_by, job, deadline_ms, firewall_revision, boot_purpose";
const COMPUTER_ID_FIELD: &str = "computer_lifecycles.computer_id";
const KIND_FIELD: &str = "computer_lifecycles.kind";
const TEMPLATE_FIELD: &str = "computer_lifecycles.template_id";
const PINNED_FIELD: &str = "computer_lifecycles.pinned_version";
const BOOT_FIELD: &str = "computer_lifecycles.boot";
const PURPOSE_FIELD: &str = "computer_lifecycles.boot_purpose";
const REVISION_FIELD: &str = "computer_lifecycles.revision";
const FIREWALL_REVISION_FIELD: &str = "computer_lifecycles.firewall_revision";
const INTENT_FIELD: &str = "computer_lifecycles.intent";
const INTENT_MS_FIELD: &str = "computer_lifecycles.intent_ms";
const DEADLINE_FIELD: &str = "computer_lifecycles.deadline_ms";

text_enum! {
    ComputerKind as "computer kind" {
        Independent = "independent",
        Draft = "draft",
        Linked = "linked",
        Disposable = "disposable",
    }
}

text_enum! {
    BootPurpose as "computer boot purpose" {
        Unconfirmed = "unconfirmed",
        Normal = "normal",
        Maintenance = "maintenance",
    }
}

text_enum! {
    Intent as "computer intent" {
        Create = "create",
        Start = "start",
        Stop = "stop",
        Capture = "capture",
        Clone = "clone",
        Export = "export",
        Discard = "discard",
    }
}

impl Intent {
    fn boots(self) -> bool {
        matches!(self, Self::Create | Self::Start)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error(transparent)]
    Store(#[from] ComputerStoreError),
    #[error("the {0} changed since it was read; read it again and retry")]
    Changed(&'static str),
    #[error("computer {computer} is busy until its {intent} finishes")]
    Busy {
        computer: ComputerId,
        intent: Intent,
    },
    #[error("no {what} `{name}`")]
    Missing { what: &'static str, name: String },
    #[error("a {kind} computer cannot {action}")]
    Kind {
        kind: ComputerKind,
        action: &'static str,
    },
    #[error("template system {system} is {state} and cannot {action}")]
    State {
        system: SystemId,
        state: SystemState,
        action: &'static str,
    },
    #[error("template {0} has no published version")]
    Unpublished(ComputerId),
    #[error("it is still in use: {}", describe(.0))]
    Referenced(Vec<Reference>),
    #[error("a {what} named `{name}` already exists")]
    NameTaken { what: &'static str, name: String },
    #[error(
        "firewall profile `{0}` comes from the hub that manages this machine; edit it on the hub"
    )]
    HubProfile(String),
    #[error(
        "firewall profile `{0}` was detached from its hub; use it as a local profile before editing it"
    )]
    DetachedProfile(String),
    #[error(
        "firewall profile `{0}` is still managed by the hub; withdraw it on the hub, then use it as a local profile once it detaches"
    )]
    StillOnHub(String),
}

impl From<SessionError> for LifecycleError {
    fn from(error: SessionError) -> Self {
        Self::Store(error.into())
    }
}

impl From<rusqlite::Error> for LifecycleError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

impl LifecycleError {
    pub(super) fn missing(what: &'static str, name: impl ToString) -> Self {
        Self::Missing {
            what,
            name: name.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reference {
    Pinned(ComputerId),
    Booted(ComputerId),
    Linked(ComputerId),
    Derived(SystemId),
    System(SystemId),
    Follows(ComputerId),
}

impl fmt::Display for Reference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pinned(computer) => write!(formatter, "computer {computer} is pinned to it"),
            Self::Booted(computer) => write!(formatter, "computer {computer} runs from it"),
            Self::Linked(computer) => write!(formatter, "computer {computer} is linked to it"),
            Self::Derived(system) => write!(formatter, "system {system} is built on it"),
            Self::System(system) => write!(formatter, "system {system} still exists"),
            Self::Follows(computer) => write!(formatter, "computer {computer} follows it"),
        }
    }
}

fn describe(references: &[Reference]) -> String {
    references
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launch {
    pub by: Option<String>,
    pub job: Option<String>,
    pub deadline_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub intent: Intent,
    pub owner: String,
    pub plan: Option<String>,
    pub since_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub owner: String,
    pub plan: Option<String>,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub computer: ComputerId,
    pub intent: Intent,
    pub revision: u64,
    pub boot: u64,
    pub system: Option<SystemId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lifecycle {
    pub computer: ComputerId,
    pub firewall_revision: u64,
    pub kind: ComputerKind,
    pub template: Option<ComputerId>,
    pub pinned: Option<u32>,
    pub system: Option<SystemId>,
    pub boot: u64,
    pub boot_purpose: BootPurpose,
    pub revision: u64,
    pub pending: Option<Pending>,
    pub launch: Launch,
}

impl Lifecycle {
    pub fn lease(&self) -> Option<Lease> {
        self.pending.as_ref().map(|pending| Lease {
            computer: self.computer,
            intent: pending.intent,
            revision: self.revision,
            boot: self.boot,
            system: self.system,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Independent {
        from: Option<SystemId>,
    },
    Linked {
        template: ComputerId,
        pinned: Option<u32>,
    },
    Disposable {
        from: Option<SystemId>,
        launch: Launch,
    },
}

impl ComputerStore {
    /// Records a computer that belongs to `space` and is being created.
    pub fn insert_as(
        &mut self,
        record: &ComputerRecord,
        origin: &Origin,
        space: SpaceId,
        claim: &Claim,
    ) -> Result<Lease, LifecycleError> {
        let transaction = self.immediate()?;
        insert_record(&transaction, record, space)?;
        let mut purpose = BootPurpose::Normal;
        let (kind, template, pinned, system, launch) = match origin {
            Origin::Independent { from } => {
                check_source(&transaction, *from, &[SystemState::Published])?;
                (ComputerKind::Independent, None, None, *from, None)
            }
            Origin::Linked { template, pinned } => {
                if let Some(version) = pinned {
                    published_version(&transaction, *template, *version)?;
                } else if !template_exists(&transaction, *template)? {
                    return Err(LifecycleError::missing(TEMPLATE, template));
                }
                (ComputerKind::Linked, Some(*template), *pinned, None, None)
            }
            Origin::Disposable { from, launch } => {
                let source = check_source(
                    &transaction,
                    *from,
                    &[
                        SystemState::Published,
                        SystemState::Tested,
                        SystemState::Candidate,
                    ],
                )?;
                if matches!(source, Some(SystemState::Candidate | SystemState::Tested)) {
                    purpose = BootPurpose::Maintenance;
                }
                (ComputerKind::Disposable, None, None, *from, Some(launch))
            }
        };
        transaction.execute(
            "INSERT INTO computer_lifecycles (computer_id, kind, template_id, pinned_version, \
                 system_id, launched_by, job, deadline_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                record.id.to_string(),
                kind.as_str(),
                template.map(|template| template.to_string()),
                pinned,
                system.map(SystemId::get),
                launch.and_then(|launch| launch.by.as_deref()),
                launch.and_then(|launch| launch.job.as_deref()),
                launch
                    .and_then(|launch| launch.deadline_ms)
                    .map(|deadline| to_i64(deadline, DEADLINE_FIELD))
                    .transpose()?,
            ],
        )?;
        let lease = claim_in(
            &transaction,
            &required(&transaction, record.id)?,
            Intent::Create,
            claim,
            purpose,
        )?;
        transaction.commit()?;
        Ok(lease)
    }

    pub fn lifecycle(&self, computer: ComputerId) -> Result<Option<Lifecycle>, LifecycleError> {
        lifecycle_in(self.database.connection(), computer)
    }

    pub fn lifecycles(&self) -> Result<Vec<Lifecycle>, LifecycleError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {COLUMNS} FROM computer_lifecycles ORDER BY computer_id"
        ))?;
        let mut rows = statement.query([])?;
        let mut lifecycles = Vec::new();
        while let Some(row) = rows.next()? {
            lifecycles.push(lifecycle_row(row)?);
        }
        Ok(lifecycles)
    }

    pub fn begin(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        intent: Intent,
        claim: &Claim,
    ) -> Result<Lease, LifecycleError> {
        self.begin_for(
            computer,
            expected_revision,
            intent,
            claim,
            BootPurpose::Normal,
        )
    }

    pub fn begin_start(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        claim: &Claim,
        purpose: BootPurpose,
    ) -> Result<Lease, LifecycleError> {
        self.begin_for(computer, expected_revision, Intent::Start, claim, purpose)
    }

    fn begin_for(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        intent: Intent,
        claim: &Claim,
        purpose: BootPurpose,
    ) -> Result<Lease, LifecycleError> {
        let transaction = self.immediate()?;
        let lifecycle = required(&transaction, computer)?;
        if let Some(pending) = &lifecycle.pending {
            return Err(LifecycleError::Busy {
                computer,
                intent: pending.intent,
            });
        }
        if lifecycle.revision != expected_revision {
            return Err(LifecycleError::Changed(COMPUTER));
        }
        let lease = claim_in(&transaction, &lifecycle, intent, claim, purpose)?;
        transaction.commit()?;
        Ok(lease)
    }

    pub fn finish(&mut self, lease: &Lease, running: bool) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        let lifecycle = held(&transaction, lease)?;
        let system = match lifecycle.kind {
            ComputerKind::Disposable => lifecycle.system,
            ComputerKind::Linked if running => lifecycle.system,
            ComputerKind::Independent | ComputerKind::Draft | ComputerKind::Linked => None,
        };
        let revision = release(&transaction, &lifecycle, system)?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn set_launch(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        launch: &Launch,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        let revision = bump(&transaction, computer, expected_revision)?;
        transaction.execute(
            "UPDATE computer_lifecycles SET launched_by = ?2, job = ?3, deadline_ms = ?4 \
             WHERE computer_id = ?1",
            params![
                computer.to_string(),
                launch.by,
                launch.job,
                launch
                    .deadline_ms
                    .map(|deadline| to_i64(deadline, DEADLINE_FIELD))
                    .transpose()?,
            ],
        )?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn set_pin(
        &mut self,
        computer: ComputerId,
        expected_revision: u64,
        pinned: Option<u32>,
    ) -> Result<u64, LifecycleError> {
        let transaction = self.immediate()?;
        let lifecycle = required(&transaction, computer)?;
        let (ComputerKind::Linked, Some(template)) = (lifecycle.kind, lifecycle.template) else {
            return Err(LifecycleError::Kind {
                kind: lifecycle.kind,
                action: PIN,
            });
        };
        if lifecycle.pending.is_some() {
            return Err(LifecycleError::Changed(COMPUTER));
        }
        if let Some(version) = pinned {
            published_version(&transaction, template, version)?;
        }
        let revision = bump(&transaction, computer, expected_revision)?;
        transaction.execute(
            "UPDATE computer_lifecycles SET pinned_version = ?2 WHERE computer_id = ?1",
            params![computer.to_string(), pinned],
        )?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn resolve(&self, computer: ComputerId) -> Result<Option<TemplateSystem>, LifecycleError> {
        let connection = self.database.connection();
        let lifecycle = required(connection, computer)?;
        match (lifecycle.kind, lifecycle.template, lifecycle.system) {
            (ComputerKind::Linked, Some(template), _) => {
                resolve_linked(connection, template, lifecycle.pinned).map(Some)
            }
            (ComputerKind::Disposable, _, Some(system)) => system_in(connection, system),
            _ => Ok(None),
        }
    }
}

pub(super) fn insert_independent(
    transaction: &Transaction<'_>,
    computer: ComputerId,
) -> Result<(), ComputerStoreError> {
    transaction.execute(
        "INSERT INTO computer_lifecycles (computer_id, kind, boot_purpose) VALUES (?1, ?2, ?3)",
        params![
            computer.to_string(),
            ComputerKind::Independent.as_str(),
            BootPurpose::Normal.as_str()
        ],
    )?;
    Ok(())
}

pub(super) fn insert_draft(
    transaction: &Transaction<'_>,
    computer: ComputerId,
) -> Result<(), LifecycleError> {
    transaction.execute(
        "INSERT INTO computer_lifecycles (computer_id, kind, template_id) VALUES (?1, ?2, ?1)",
        params![computer.to_string(), ComputerKind::Draft.as_str()],
    )?;
    Ok(())
}

pub(super) fn claim_in(
    transaction: &Transaction<'_>,
    lifecycle: &Lifecycle,
    intent: Intent,
    claim: &Claim,
    purpose: BootPurpose,
) -> Result<Lease, LifecycleError> {
    let boots = intent.boots();
    if boots && lifecycle.kind == ComputerKind::Disposable && lifecycle.boot > 0 {
        return Err(LifecycleError::Kind {
            kind: lifecycle.kind,
            action: START_AGAIN,
        });
    }
    let system = match (boots, lifecycle.kind, lifecycle.template) {
        (true, ComputerKind::Linked, Some(template)) => {
            Some(resolve_linked(transaction, template, lifecycle.pinned)?.id)
        }
        _ => lifecycle.system,
    };
    let purpose = if !boots {
        lifecycle.boot_purpose
    } else if lifecycle.kind == ComputerKind::Draft {
        stale_candidates(transaction, lifecycle.computer)?;
        BootPurpose::Maintenance
    } else {
        purpose
    };
    let lease = Lease {
        computer: lifecycle.computer,
        intent,
        revision: lifecycle.revision + 1,
        boot: lifecycle.boot + u64::from(boots),
        system,
    };
    transaction.execute(
        "UPDATE computer_lifecycles SET system_id = ?2, boot = ?3, revision = ?4, intent = ?5, \
             intent_owner = ?6, intent_plan = ?7, intent_ms = ?8, boot_purpose = ?9 \
         WHERE computer_id = ?1",
        params![
            lease.computer.to_string(),
            system.map(SystemId::get),
            to_i64(lease.boot, BOOT_FIELD)?,
            to_i64(lease.revision, REVISION_FIELD)?,
            intent.as_str(),
            claim.owner,
            claim.plan,
            to_i64(claim.now_ms, INTENT_MS_FIELD)?,
            purpose.as_str(),
        ],
    )?;
    Ok(lease)
}

pub(super) fn held(
    transaction: &Transaction<'_>,
    lease: &Lease,
) -> Result<Lifecycle, LifecycleError> {
    let lifecycle = required(transaction, lease.computer)?;
    let holds = lifecycle.revision == lease.revision
        && lifecycle.boot == lease.boot
        && lifecycle.pending.as_ref().map(|pending| pending.intent) == Some(lease.intent);
    match holds {
        true => Ok(lifecycle),
        false => Err(LifecycleError::Changed(COMPUTER)),
    }
}

pub(super) fn release(
    transaction: &Transaction<'_>,
    lifecycle: &Lifecycle,
    system: Option<SystemId>,
) -> Result<u64, LifecycleError> {
    let revision = lifecycle.revision + 1;
    transaction.execute(
        "UPDATE computer_lifecycles SET system_id = ?2, revision = ?3, intent = NULL, \
             intent_owner = NULL, intent_plan = NULL, intent_ms = NULL \
         WHERE computer_id = ?1",
        params![
            lifecycle.computer.to_string(),
            system.map(SystemId::get),
            to_i64(revision, REVISION_FIELD)?,
        ],
    )?;
    Ok(revision)
}

pub(super) fn bump(
    transaction: &Transaction<'_>,
    computer: ComputerId,
    expected_revision: u64,
) -> Result<u64, LifecycleError> {
    let revision = expected_revision + 1;
    let changed = transaction.execute(
        "UPDATE computer_lifecycles SET revision = ?3 WHERE computer_id = ?1 AND revision = ?2",
        params![
            computer.to_string(),
            to_i64(expected_revision, REVISION_FIELD)?,
            to_i64(revision, REVISION_FIELD)?,
        ],
    )?;
    match changed {
        0 if lifecycle_in(transaction, computer)?.is_none() => {
            Err(LifecycleError::missing(COMPUTER, computer))
        }
        0 => Err(LifecycleError::Changed(COMPUTER)),
        _ => Ok(revision),
    }
}

fn check_source(
    connection: &Connection,
    system: Option<SystemId>,
    allowed: &[SystemState],
) -> Result<Option<SystemState>, LifecycleError> {
    let Some(system) = system else {
        return Ok(None);
    };
    let found =
        system_in(connection, system)?.ok_or_else(|| LifecycleError::missing(SYSTEM, system))?;
    match allowed.contains(&found.state) {
        true => Ok(Some(found.state)),
        false => Err(LifecycleError::State {
            system,
            state: found.state,
            action: LAUNCH,
        }),
    }
}

fn template_exists(connection: &Connection, template: ComputerId) -> Result<bool, LifecycleError> {
    Ok(connection
        .prepare_cached("SELECT 1 FROM computer_templates WHERE template_id = ?1")?
        .exists([template.to_string()])?)
}

fn resolve_linked(
    connection: &Connection,
    template: ComputerId,
    pinned: Option<u32>,
) -> Result<TemplateSystem, LifecycleError> {
    let version = match pinned {
        Some(version) => version,
        None => {
            current_version(connection, template)?.ok_or(LifecycleError::Unpublished(template))?
        }
    };
    published_version(connection, template, version)
}

pub(super) fn required(
    connection: &Connection,
    computer: ComputerId,
) -> Result<Lifecycle, LifecycleError> {
    lifecycle_in(connection, computer)?.ok_or_else(|| LifecycleError::missing(COMPUTER, computer))
}

fn lifecycle_in(
    connection: &Connection,
    computer: ComputerId,
) -> Result<Option<Lifecycle>, LifecycleError> {
    connection
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM computer_lifecycles WHERE computer_id = ?1"
        ))?
        .query_row([computer.to_string()], |row| Ok(lifecycle_row(row)))
        .optional()?
        .transpose()
}

fn lifecycle_row(row: &Row<'_>) -> Result<Lifecycle, LifecycleError> {
    let computer: String = row.get(0)?;
    let template: Option<String> = row.get(2)?;
    let pinned: Option<i64> = row.get(3)?;
    let intent: Option<String> = row.get(7)?;
    let pending = match intent {
        Some(intent) => Some(Pending {
            intent: intent.parse().map_err(|error: UnknownVariant| {
                SessionError::CorruptDatabaseValue {
                    field: INTENT_FIELD,
                    reason: error.to_string(),
                }
            })?,
            owner: row.get(8)?,
            plan: row.get(9)?,
            since_ms: from_i64(row.get(10)?, INTENT_MS_FIELD)?,
        }),
        None => None,
    };
    let deadline: Option<i64> = row.get(13)?;
    Ok(Lifecycle {
        computer: parse_computer_id(&computer, COMPUTER_ID_FIELD)?,
        firewall_revision: from_i64(row.get(14)?, FIREWALL_REVISION_FIELD)?,
        kind: parse_column(row, 1, KIND_FIELD)?,
        template: template
            .map(|template| parse_computer_id(&template, TEMPLATE_FIELD))
            .transpose()?,
        pinned: pinned
            .map(|pinned| version_number(pinned, PINNED_FIELD))
            .transpose()?,
        system: row.get::<_, Option<i64>>(4)?.map(SystemId),
        boot: from_i64(row.get(5)?, BOOT_FIELD)?,
        boot_purpose: parse_column(row, 15, PURPOSE_FIELD)?,
        revision: from_i64(row.get(6)?, REVISION_FIELD)?,
        pending,
        launch: Launch {
            by: row.get(11)?,
            job: row.get(12)?,
            deadline_ms: deadline
                .map(|deadline| from_i64(deadline, DEADLINE_FIELD))
                .transpose()?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{BootPurpose, Intent, Launch, LifecycleError, Origin};
    use crate::StateDir;
    use crate::computers::ComputerStore;
    use crate::computers::tests::{claim, fixture, record};
    use crate::spaces::GENERAL;

    const NAME: &str = "review-82";
    const JOB: &str = "job-7";
    const DEADLINE: u64 = 3_600_000;

    #[test]
    fn one_operation_at_a_time_across_stores_and_a_reconciler_can_finish_it() {
        let (temp, mut store) = fixture();
        let mut other = ComputerStore::open(&StateDir::from_path(temp.path().to_owned())).unwrap();
        let created = store
            .insert_as(
                &record(NAME),
                &Origin::Independent { from: None },
                GENERAL,
                &claim(),
            )
            .unwrap();
        let computer = created.computer;
        let revision = store.finish(&created, true).unwrap();
        let stopping = store
            .begin(computer, revision, Intent::Stop, &claim())
            .unwrap();

        assert!(matches!(
            other.begin(computer, stopping.revision, Intent::Discard, &claim()),
            Err(LifecycleError::Busy {
                intent: Intent::Stop,
                ..
            })
        ));
        let pending = other.lifecycle(computer).unwrap().unwrap();
        assert_eq!(pending.lease(), Some(stopping.clone()));
        other.finish(&stopping, false).unwrap();
        assert!(matches!(
            store.finish(&stopping, false),
            Err(LifecycleError::Changed(_))
        ));
        assert!(matches!(
            store.begin(computer, revision, Intent::Start, &claim()),
            Err(LifecycleError::Changed(_))
        ));
    }

    #[test]
    fn maintenance_survives_recovery_and_a_stop_until_the_next_normal_boot() {
        let (temp, mut store) = fixture();
        let record = record(NAME);
        store.insert(&record, GENERAL).unwrap();
        let id = record.id;
        let start = store
            .begin_start(id, 0, &claim(), BootPurpose::Maintenance)
            .unwrap();
        drop(store);

        let mut store = ComputerStore::open(&StateDir::from_path(temp.path().to_owned())).unwrap();
        let recovered = store.lifecycle(id).unwrap().unwrap();
        assert_eq!(recovered.boot_purpose, BootPurpose::Maintenance);
        assert_eq!(recovered.lease(), Some(start.clone()));
        let running = store.finish(&start, true).unwrap();
        let stop = store.begin(id, running, Intent::Stop, &claim()).unwrap();
        let stopped = store.finish(&stop, false).unwrap();
        assert_eq!(
            store.lifecycle(id).unwrap().unwrap().boot_purpose,
            BootPurpose::Maintenance
        );
        let next = store
            .begin_start(id, stopped, &claim(), BootPurpose::Normal)
            .unwrap();
        assert_eq!(next.boot, start.boot + 1);
        assert_eq!(
            store.lifecycle(id).unwrap().unwrap().boot_purpose,
            BootPurpose::Normal
        );
    }

    #[test]
    fn every_change_moves_the_revision_by_one_and_only_a_boot_moves_the_boot() {
        let (_temp, mut store) = fixture();
        let created = store
            .insert_as(
                &record(NAME),
                &Origin::Independent { from: None },
                GENERAL,
                &claim(),
            )
            .unwrap();
        assert_eq!((created.revision, created.boot), (1, 1));
        let computer = created.computer;
        let finished = store.finish(&created, true).unwrap();
        let stopping = store
            .begin(computer, finished, Intent::Stop, &claim())
            .unwrap();
        let stopped = store.finish(&stopping, false).unwrap();
        let starting = store
            .begin(computer, stopped, Intent::Start, &claim())
            .unwrap();

        assert_eq!(
            (finished, stopping.revision, stopped, starting.revision),
            (2, 3, 4, 5)
        );
        assert_eq!((stopping.boot, starting.boot), (1, 2));
    }

    #[test]
    fn a_disposable_keeps_its_launch_and_its_deadline_moves_only_as_read() {
        let (_temp, mut store) = fixture();
        let launch = Launch {
            by: Some(claim().owner),
            job: Some(JOB.to_owned()),
            deadline_ms: Some(DEADLINE),
        };
        let created = store
            .insert_as(
                &record(NAME),
                &Origin::Disposable {
                    from: None,
                    launch: launch.clone(),
                },
                GENERAL,
                &claim(),
            )
            .unwrap();
        let computer = created.computer;
        assert_eq!(store.lifecycle(computer).unwrap().unwrap().launch, launch);
        let revision = store.finish(&created, true).unwrap();
        let later = Launch {
            deadline_ms: Some(DEADLINE * 2),
            ..launch
        };

        assert!(matches!(
            store.set_launch(computer, created.revision, &later),
            Err(LifecycleError::Changed(_))
        ));
        store.set_launch(computer, revision, &later).unwrap();
        assert_eq!(store.lifecycle(computer).unwrap().unwrap().launch, later);
    }
}
